//! Global transport automation write style and live pass coordination.
mod graph_pair;
use super::EditorView;
use super::waveform::toggle_button_with_style;
use crate::theme;
use gpui::{Context, Div, Stateful, prelude::*, px};
use hex_project::{AutomationMode, AutomationWriteStyle, DeviceId, MixerLaneTarget, TrackId};
use hex_session::automation_pass::{
    AutomationPassClock, AutomationPassCommit, AutomationPassCoordinator, AutomationPassEvent,
    AutomationPassLaneKey, PassProvenance,
};
use hex_session::service::Request;
use std::collections::BTreeMap;
use std::sync::atomic::Ordering::Acquire;

pub(super) const WRITE_TINT_OPACITY: f32 = 0.42;

/// Control-side console automation pass state owned by [`super::domains::RecordingState`].
#[derive(Default)]
pub(in crate::editor) struct ConsoleAutomationState {
    pub(in crate::editor) pass: AutomationPassCoordinator,
    /// Last discrete click per lane supplies both display value and the
    /// earliest valid release when Stop arrives before the next callback.
    latched_events: BTreeMap<AutomationPassLaneKey, AutomationPassEvent>,
    last_switch_source: Option<PassProvenance>,
    pub(super) graph_pair: Option<graph_pair::GraphPairTake>,
    pub(super) pending_graph: Option<(graph_pair::GraphPreview, super::pending_edit::Receipt)>,
    style: AutomationWriteStyle,
    /// Style in the last received project, so an older event cannot undo a newer click.
    project_style: AutomationWriteStyle,
    next_sequence: u64,
}

impl ConsoleAutomationState {
    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) fn latch_for_test(&mut self) {
        self.style = AutomationWriteStyle::Latch;
    }

    pub(in crate::editor) fn is_active(&self) -> bool {
        self.graph_pair.is_some() || self.pass.is_active() || !self.latched_events.is_empty()
    }

    pub(in crate::editor) fn has_latched(&self) -> bool {
        self.graph_pair.as_ref().is_some_and(|t| t.latched)
            || self.pass.has_latched_lanes()
            || !self.latched_events.is_empty()
    }

    pub(in crate::editor) fn latched_value(&self, key: AutomationPassLaneKey) -> Option<f32> {
        self.latched_events.get(&key).map(|event| event.value)
    }

    pub(in crate::editor) fn is_lane_latched(&self, key: AutomationPassLaneKey) -> bool {
        self.pass.is_lane_latched(key) || self.latched_events.contains_key(&key)
    }

    pub(in crate::editor) fn clear(&mut self) {
        self.graph_pair = None;
        self.pass.clear();
        self.latched_events.clear();
        self.last_switch_source = None;
    }

    fn next_seq(&mut self) -> u64 {
        self.next_sequence = self.next_sequence.saturating_add(1).max(1);
        self.next_sequence
    }
}

fn playing_clock(
    observation: hex_audio::prepared::TransportObservation,
) -> Option<AutomationPassClock> {
    observation.playing.then_some(AutomationPassClock {
        performance_frame: observation.performance_frame,
        content_frame: observation.arrangement_frame,
        loop_pass: observation.loop_state.map_or(0, |state| state.pass),
    })
}

/// A Touch toggle occupies one scheduled frame, even at the last frame of a loop.
pub(super) fn toggle_end(
    clock: AutomationPassClock,
    region: Option<hex_project::LoopRegion>,
) -> Option<AutomationPassClock> {
    let mut end = AutomationPassClock {
        performance_frame: clock.performance_frame.checked_add(1)?,
        content_frame: clock.content_frame.checked_add(1)?,
        loop_pass: clock.loop_pass,
    };
    if let Some(region) = region.filter(|r| r.enabled() && r.end() == end.content_frame) {
        end.content_frame = region.start();
        end.loop_pass = end.loop_pass.checked_add(1)?;
    }
    Some(end)
}

impl EditorView {
    /// Adopt the received project's style when it changed or the project did.
    pub(in crate::editor) fn sync_automation_write_style(&mut self, replaced: bool) {
        let Some(state) = &self.state else { return };
        let saved = state.project.automation_write_style();
        let automation = &mut self.recording.console_automation;
        if replaced || automation.project_style != saved {
            automation.project_style = saved;
            automation.style = saved;
        }
    }

    pub(super) fn writing_track_automation(&self, track: TrackId) -> bool {
        if self.recording.gain.writing_track() == Some(track) {
            return true;
        }
        let Some(state) = &self.state else {
            return false;
        };
        let owns = |key: AutomationPassLaneKey| {
            key.owner_in_project(&state.project)
                == Some(hex_project::AutomationModeOwner::Track(track))
        };
        self.recording
            .console_automation
            .graph_pair
            .as_ref()
            .is_some_and(|take| {
                take.pass
                    .has_writing_lanes_for_owner(hex_project::AutomationModeOwner::Track(track))
            })
            || self
                .recording
                .native_automation
                .writing_devices()
                .any(|device| {
                    owns(AutomationPassLaneKey::NativeDevice {
                        device,
                        target: hex_lattice_contract::DeviceAutomationTarget::HostBypass,
                    })
                })
            || self
                .recording
                .console_automation
                .latched_events
                .keys()
                .copied()
                .any(owns)
    }

    pub(super) fn automation_write_mode(&self) -> Option<AutomationMode> {
        self.automation_record_armed()
            .then(|| self.recording.console_automation.style.into())
    }

    pub(super) fn automation_release(&self) -> hex_engine::LiveOverrideRelease {
        if self.automation_write_mode() == Some(AutomationMode::Latch) {
            hex_engine::LiveOverrideRelease::HoldLatch
        } else {
            hex_engine::LiveOverrideRelease::Rejoin
        }
    }

    /// Resolve the active writing [`AutomationMode`] for any device (effect,
    /// instrument, MIDI processor, or VST3) owned by a Track, Return, Main, or Source.
    pub(in crate::editor) fn device_writes_live_automation(
        &self,
        device: DeviceId,
    ) -> Option<AutomationMode> {
        let project = &self.state.as_ref()?.project;
        AutomationPassLaneKey::NativeDevice {
            device,
            target: hex_lattice_contract::DeviceAutomationTarget::HostBypass,
        }
        .owner_in_project(project)?;
        self.automation_write_mode()
    }

    pub(super) fn current_pass_clock(&self) -> Option<AutomationPassClock> {
        // The displayed cursor is latency-compensated. Automation is scheduled
        // against the applied graph's matching arrangement and performance clocks.
        let observation = self.capture_transport_snapshot().1?;
        playing_clock(observation)
    }

    fn current_pass_provenance(&self) -> Option<PassProvenance> {
        let state = self.state.as_ref()?;
        let status = self.audio_status()?;
        Some(PassProvenance {
            project_generation: self.project_generation,
            canonical_revision: state.revision,
            audio_revision: status.applied_revision.load(Acquire).max(1),
            transport_epoch: status.transport_epoch.load(Acquire).max(1),
            gesture_epoch: 1,
            sample_rate: state.project.sample_rate(),
        })
    }

    pub(super) fn transport_automation_mode_control(
        &self,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let theme = theme::ActiveTheme::get(cx);
        let (label, tooltip) = match self.recording.console_automation.style {
            AutomationWriteStyle::Touch => ("touch", "write until release · click for latch"),
            AutomationWriteStyle::Latch => {
                ("latch", "hold after release until stop · click for touch")
            }
        };
        let mut style = theme::action_style(theme);
        if self.recording.console_automation.has_latched() {
            style.text = theme::color_in(theme, theme::PaletteRole::WarmAccent);
        }
        toggle_button_with_style(label, tooltip, ("transport-automation-mode", 0), style)
            .debug_selector(|| "transport-automation-mode".into())
            .w_auto()
            .h(px(18.0))
            .px(px(5.0))
            .text_size(px(10.0))
            .flex_shrink_0()
            .on_click(cx.listener(|view, _, _, cx| {
                cx.stop_propagation();
                view.finish_automation_pass_before_stop();
                let style = view.recording.console_automation.style.toggled();
                if view.enqueue(Request::SetAutomationWriteStyle {
                    project_generation: view.project_generation,
                    style,
                }) {
                    view.recording.console_automation.style = style;
                }
                cx.notify();
            }))
    }

    /// Attempt to route a live Track Mute button click into active Touch/Latch
    /// automation capture instead of mutating static track mute directly.
    /// Returns `true` when captured as live automation.
    pub(in crate::editor) fn try_record_live_mute_toggle(&mut self, track: TrackId) -> bool {
        let key = AutomationPassLaneKey::TrackMixer {
            track,
            target: MixerLaneTarget::Mute,
        };
        self.record_automation_toggle(key, |project, beat, reading| {
            let track = project.track(track)?;
            Some(
                track.muted()
                    || (reading && track.mute_lane().value_at(beat).is_some_and(|v| v >= 0.5)),
            )
        })
    }

    /// Attempt to route a live Device `HostBypass` toggle into active Touch/Latch
    /// automation capture on its owning Track, Return, or Main.
    /// Returns `true` when captured as live automation.
    pub(in crate::editor) fn try_record_live_device_bypass_toggle(
        &mut self,
        device: DeviceId,
    ) -> bool {
        let key = AutomationPassLaneKey::NativeDevice {
            device,
            target: hex_lattice_contract::DeviceAutomationTarget::HostBypass,
        };
        self.record_automation_toggle(key, |project, beat, reading| {
            let device = project.device(device)?;
            Some(
                device
                    .automation_target(hex_lattice_contract::DeviceAutomationTarget::HostBypass)
                    .filter(|lane| reading && lane.is_reading())
                    .and_then(|lane| lane.value_at(beat))
                    .map_or(device.bypassed(), |v| v.get() >= 0.5),
            )
        })
    }

    fn record_automation_toggle(
        &mut self,
        key: AutomationPassLaneKey,
        read: impl FnOnce(&hex_project::Project, hex_project::BeatTime, bool) -> Option<bool>,
    ) -> bool {
        let Some(mode) = self.automation_write_mode() else {
            return false;
        };
        let Some(clock) = self.current_pass_clock() else {
            if self.audio_status().is_some_and(|s| s.playing.load(Acquire)) {
                self.error = Some("automation clock unavailable · try again".into());
                return true;
            }
            return false;
        };
        let Some(provenance) = self.current_pass_provenance() else {
            return false;
        };
        let Some(project) = self.state.as_ref().map(|s| s.project.clone()) else {
            return false;
        };
        // Resolve the switch at the exact clock used for this event. A
        // previous latch takes precedence until the pass is committed.
        let current = if let Some(value) = self.recording.console_automation.latched_value(key) {
            value >= 0.5
        } else {
            let Ok(beat) = project.tempo_map().frame_to_beat(clock.content_frame) else {
                self.error = Some("automation clock exhausted".into());
                return true;
            };
            let reading = key
                .owner_in_project(&project)
                .and_then(|owner| project.automation_mode(owner))
                .is_some_and(AutomationMode::reads_automation);
            let Some(current) = read(&project, beat, reading) else {
                return false;
            };
            current
        };
        let value = if current { 0.0 } else { 1.0 };
        let seq = self.recording.console_automation.next_seq();
        let event = AutomationPassEvent {
            sequence: seq,
            clock,
            value,
        };
        let end = if mode.holds_after_release() {
            clock
        } else if let Some(end) = toggle_end(clock, project.loop_region()) {
            end
        } else {
            self.error = Some("automation clock exhausted".into());
            return true;
        };
        let pass = &mut self.recording.console_automation.pass;
        if let Err(reason) = pass.begin_lane_with_mode(&project, provenance, key, event, mode) {
            self.error = Some(reason.into());
            return true;
        }
        let released = pass.release_lane(&project, key, end);
        self.show_recording_automation();
        match released {
            Ok(None) => {
                self.recording.console_automation.last_switch_source = Some(provenance);
                self.recording
                    .console_automation
                    .latched_events
                    .insert(key, event);
                if let AutomationPassLaneKey::TrackMixer {
                    track,
                    target: MixerLaneTarget::Mute,
                } = key
                    && let Some(audio) = self.audio.as_mut()
                {
                    let target = hex_audio::gain_recording::Target {
                        track_id: track.value(),
                        control: hex_engine::MixerRecordingControl::Mute,
                        project_generation: provenance.project_generation,
                        canonical_revision: provenance.canonical_revision,
                        audio_revision: provenance.audio_revision,
                        transport_epoch: provenance.transport_epoch,
                        recording_epoch: 1,
                        gesture_serial: seq,
                        sample_rate: provenance.sample_rate,
                    };
                    if let Err(reason) = audio.control.monitor_latched_mute(target, value >= 0.5) {
                        self.error = Some(reason.into());
                    }
                }
                if let AutomationPassLaneKey::NativeDevice {
                    device,
                    target: hex_lattice_contract::DeviceAutomationTarget::HostBypass,
                } = key
                    && let Err(reason) =
                        self.monitor_latched_bypass(device, value >= 0.5, provenance)
                {
                    self.error = Some(reason.into());
                }
            }
            Ok(Some(commit)) => {
                if !commit.is_empty() {
                    self.enqueue(hex_session::service::Request::CommitAutomationPass {
                        project_generation: self.project_generation,
                        revision: provenance.canonical_revision,
                        pass: commit,
                    });
                }
            }
            Err(reason) => self.error = Some(reason.into()),
        }
        true
    }

    /// Flush all active/latched console automation lanes across every owner
    /// (sending coordinated `FlushAll` to `hex-audio` before transport stop/pause/seek),
    /// committing discrete lanes without modifying saved owner modes.
    pub(in crate::editor) fn flush_all_automation_pass(&mut self) -> bool {
        if let Some(audio) = self.audio.as_mut() {
            let _ = audio.control.gain_flush_all();
            let _ = audio.control.native_parameter_flush_all();
        }
        let Some(state) = self.state.as_ref() else {
            self.recording.console_automation.clear();
            return false;
        };
        let revision = state.revision;
        let Some(commit) = self.seal_switches(self.current_pass_clock()) else {
            return false;
        };
        if commit.is_empty() {
            return false;
        }
        // A live fader owns the edit fence until its checked end arrives.
        // Keep the switches with that take for one revision and one Undo.
        if self
            .recording
            .gain
            .can_join_switches(self.project_generation, revision)
        {
            self.recording.gain.join_switches(commit);
            return true;
        }
        // The native draft must finish against its original revision first.
        // Only its acknowledged commits may advance the switch pass revision.
        let request = hex_session::service::Request::CommitAutomationPass {
            project_generation: self.project_generation,
            revision,
            pass: commit,
        };
        if self.can_queue_latch_edit() {
            self.queue_latch_edit(request)
        } else {
            self.enqueue(request)
        }
    }

    /// A preview can publish its revision before the next transport clock.
    /// Only finish an existing pass with its own last complete observation.
    fn previous_switch_clock(&self) -> Option<AutomationPassClock> {
        let source = self.recording.console_automation.last_switch_source?;
        let status = self.audio_status()?;
        let observation = status.transport_observation()?;
        let current = self.current_pass_provenance()?;
        let observed_source = PassProvenance {
            audio_revision: observation.audio_revision,
            ..current
        };
        if !status.playing.load(Acquire)
            || observation.audio_revision > current.audio_revision
            || source != observed_source
        {
            return None;
        }
        playing_clock(observation)
    }

    fn seal_switches(
        &mut self,
        clock: Option<AutomationPassClock>,
    ) -> Option<AutomationPassCommit> {
        if !self.recording.console_automation.pass.is_active() {
            return None;
        }
        let project = &self.state.as_ref()?.project;
        let Some(end) = clock.or_else(|| self.previous_switch_clock()) else {
            self.error = Some("automation clock unavailable · take still pending".into());
            return None;
        };
        // A pass excludes its end. Give a same-frame latch click the same
        // one-frame extent as a Touch toggle, including across loop wrap.
        let end = if self
            .recording
            .console_automation
            .latched_events
            .values()
            .any(|event| event.clock == end)
        {
            let Some(next) = toggle_end(end, project.loop_region()) else {
                self.error = Some("automation clock exhausted · take still pending".into());
                return None;
            };
            next
        } else {
            end
        };
        let commit = match self.recording.console_automation.pass.flush_all(
            project,
            end,
            hex_preferences::WriteEndBehavior::StayInWrite,
        ) {
            Ok(commit) => commit,
            Err(reason) => {
                self.error = Some(reason.into());
                return None;
            }
        };
        self.recording.console_automation.latched_events.clear();
        self.recording.console_automation.last_switch_source = None;
        Some(commit)
    }

    /// Graceful flush-before-stop hook called by transport Stop/Pause/Seek:
    /// flushes any active Touch/Latch console pass cleanly before transport
    /// teardown so recorded moves commit instead of being cancelled/discarded.
    pub(in crate::editor) fn finish_automation_pass_before_stop(&mut self) -> bool {
        self.recording.native_automation.finish_plugins();
        self.tick_plugin_latches();
        self.finish_editor_input(true);
        let graph_submitted = self.finish_graph_pair().unwrap_or_else(|reason| {
            self.error = Some(reason.into());
            false
        });
        if let Some(active) = self.device_panel.gesture.snapshot()
            && self.owns_vst3_recording(active.key)
            && !self.device_panel.gesture.has_pending_terminal()
            && let Some(value) = active.plugin_value
        {
            match self.device_panel.gesture.finish_plugin(value) {
                Ok(()) => {
                    self.pump_device_gesture();
                }
                Err(error) => self.error = Some(error.into()),
            }
        }
        let has_audio_active = self.audio.as_ref().is_some_and(|audio| {
            audio.control.gain_active_count() > 0
                || audio.control.native_parameter_active_count() > 0
        });
        if !self.recording.console_automation.is_active() && !has_audio_active {
            return graph_submitted;
        }
        self.flush_all_automation_pass() || has_audio_active || graph_submitted
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    use hex_project::Command;

    #[test]
    fn console_automation_state_tracks_latched_values_and_clears_cleanly() {
        let mut editor =
            hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 8).unwrap();
        let hex_project::Created::Track(t) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "t".into(),
            }))
            .unwrap()
        else {
            panic!("track");
        };
        let key = AutomationPassLaneKey::TrackMixer {
            track: t,
            target: MixerLaneTarget::Mute,
        };
        let mut state = ConsoleAutomationState::default();
        assert!(!state.is_active());
        assert!(!state.has_latched());
        state.latched_events.insert(
            key,
            AutomationPassEvent {
                sequence: 1,
                clock: AutomationPassClock {
                    performance_frame: 0,
                    content_frame: 0,
                    loop_pass: 0,
                },
                value: 1.0,
            },
        );
        assert!(state.is_active());
        assert!(state.has_latched());
        assert!(state.is_lane_latched(key));
        assert_eq!(state.latched_value(key), Some(1.0));
        state.clear();
        assert!(!state.is_active());
        assert_eq!(state.latched_value(key), None);
    }

    #[test]
    fn touch_toggle_at_the_last_frame_releases_on_the_next_pass() {
        let clock = AutomationPassClock {
            performance_frame: 91,
            content_frame: 767,
            loop_pass: 4,
        };
        let region = hex_project::LoopRegion::new(256, 768, true).unwrap();
        assert_eq!(
            toggle_end(clock, Some(region)),
            Some(AutomationPassClock {
                performance_frame: 92,
                content_frame: 256,
                loop_pass: 5,
            })
        );
        assert_eq!(
            toggle_end(clock, None),
            Some(AutomationPassClock {
                performance_frame: 92,
                content_frame: 768,
                loop_pass: 4,
            })
        );
    }

    #[cfg(feature = "ui-test-support")]
    #[gpui::test]
    fn latch_mute_changes_the_sounding_track_before_stop(cx: &mut gpui::TestAppContext) {
        check_sounding_toggle(cx, None);
    }

    #[cfg(feature = "ui-test-support")]
    #[gpui::test]
    fn latch_bypass_changes_the_sounding_device_before_stop(cx: &mut gpui::TestAppContext) {
        use hex_lattice_contract::{NativeDeviceMetadata, ParameterValue};
        let utility = hex_engine::patch_native_device_parameter(
            &hex_devices::utility::UTILITY_DEFINITION
                .default_state()
                .unwrap(),
            hex_devices::utility::parameter::MUTE,
            ParameterValue::Bool(true),
        )
        .unwrap();
        check_sounding_toggle(cx, Some(utility));
    }

    #[cfg(feature = "ui-test-support")]
    fn check_sounding_toggle(
        cx: &mut gpui::TestAppContext,
        effect: Option<hex_lattice_contract::NativeDeviceState>,
    ) {
        use hex_project::DeviceCommand;
        let mut device = None;
        let mut fixture =
            super::super::worker_ui_fixture::open_feedback_with_edits(cx, true, false, |edit| {
                if let Some(state) = effect {
                    let project = edit(Command::from(DeviceCommand::InsertMainDevice {
                        before: None,
                        state,
                    }));
                    let id = project.main_devices()[0].id();
                    edit(Command::from(DeviceCommand::ToggleDeviceBypass {
                        device: id,
                    }));
                    device = Some(id);
                }
            });
        let editor = fixture.editor.clone();
        let track = editor.update(cx, |view, _| {
            view.recording.console_automation.latch_for_test();
            view.toggle_play();
            view.state.as_ref().unwrap().project.tracks()[0].id()
        });
        let mut block = [[0.0; 2]; 256];
        let deadline = crate::test_wait::hang_deadline();
        loop {
            fixture.backend.render(&mut block).unwrap();
            if editor.update(cx, |view, cx| {
                view.tick(cx);
                view.current_pass_clock().is_some()
            }) && block.iter().flatten().any(|v| v.abs() > 0.001)
            {
                break;
            }
            assert!(std::time::Instant::now() < deadline);
        }
        editor.update(cx, |view, _| {
            view.recording.mode.set_normal_record(true);
            view.toggle_automation_record();
        });
        for muted in [true, false, true] {
            editor.update(cx, |view, _| {
                match device {
                    Some(id) => view.toggle_device_bypass(id),
                    None => view.toggle_mute(track),
                }
                assert!(view.recording.console_automation.has_latched());
            });
            for _ in 0..3 {
                fixture.backend.render(&mut block).unwrap();
                editor.update(cx, |view, cx| {
                    view.tick(cx);
                    assert!(view.error.is_none(), "{:?}", view.error);
                });
            }
            let peak = block.iter().flatten().fold(0.0_f32, |p, v| p.max(v.abs()));
            assert_eq!(peak < 1e-6, muted, "muted={muted}, peak={peak}");
        }
        editor.update(cx, |view, _| view.toggle_normal_record());
        let mut resumed = false;
        loop {
            fixture.backend.render(&mut block).unwrap();
            resumed |= block.iter().flatten().any(|v| v.abs() > 0.001);
            if editor.update(cx, |view, cx| {
                view.tick(cx);
                assert!(view.error.is_none(), "{:?}", view.error);
                let project = &view.state.as_ref().unwrap().project;
                let control = &view.audio.as_ref().unwrap().control;
                match device {
                    Some(id) => {
                        control.native_parameter_active_count() == 0
                            && project
                                .device(id)
                                .unwrap()
                                .automation_target(
                                    hex_lattice_contract::DeviceAutomationTarget::HostBypass,
                                )
                                .is_some()
                    }
                    None => {
                        control.gain_active_count() == 0
                            && !project.track(track).unwrap().mute_lane().is_empty()
                    }
                }
            }) {
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert!(resumed, "ending the pass must release the live mute");
        editor.update(cx, |view, _| view.stop());
        fixture.finish(cx);
    }

    #[cfg(feature = "ui-test-support")]
    #[gpui::test]
    fn latched_mute_and_bypass_commit_on_both_sides_of_a_loop_wrap(cx: &mut gpui::TestAppContext) {
        check_latched_loop(cx, false, false);
    }

    #[cfg(feature = "ui-test-support")]
    #[gpui::test]
    fn latched_switches_seal_during_a_preview_clock_gap(cx: &mut gpui::TestAppContext) {
        check_latched_loop(cx, true, false);
    }

    #[cfg(feature = "ui-test-support")]
    #[gpui::test]
    fn latched_switches_follow_the_loop_toggle(cx: &mut gpui::TestAppContext) {
        check_latched_loop(cx, false, true);
    }

    #[cfg(feature = "ui-test-support")]
    fn check_latched_loop(cx: &mut gpui::TestAppContext, clock_gap: bool, toggle: bool) {
        use hex_lattice_contract::{DeviceAutomationTarget, NativeDeviceMetadata};
        use hex_project::TrackCommand;
        use std::sync::atomic::Ordering::Release;
        let mut fixture = super::super::worker_ui_fixture::open_with_section_support(
            cx,
            vec![
                Command::from(TrackCommand::AddTrack {
                    name: "loop".into(),
                }),
                Command::from(hex_project::DeviceCommand::InsertMainDevice {
                    before: None,
                    state: hex_devices::utility::UTILITY_DEFINITION
                        .default_state()
                        .unwrap(),
                }),
                Command::from(TrackCommand::SetLoopRegion {
                    start: 256,
                    end: 768,
                    enabled: true,
                }),
            ],
            false,
            true,
        );
        let editor = fixture.editor.clone();
        editor.update(cx, |view, _| {
            view.recording.console_automation.style = AutomationWriteStyle::Latch;
            view.toggle_play();
        });
        let deadline = crate::test_wait::hang_deadline();
        if toggle {
            fixture.observe_recording_source.store(true, Release);
        }
        let mut started = false;
        let mut flushed = false;
        let mut switching = false;
        let mut reversed = None;
        loop {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
            let done = editor.update(cx, |view, cx| {
                view.tick(cx);
                assert!(view.error.is_none(), "automation error: {:?}", view.error);
                let Some(clock) = view.audio_status().and_then(|s| s.transport_observation())
                else {
                    return false;
                };
                if !flushed && !clock.playing {
                    return false;
                }
                let track = view.state.as_ref().unwrap().project.tracks()[0].id();
                if !started && clock.arrangement_frame == 640 {
                    view.recording.mode.set_normal_record(true);
                    view.toggle_automation_record();
                    view.toggle_mute(track);
                    assert!(view.tracks.automation_view.enabled);
                    let device = view.state.as_ref().unwrap().project.main_devices()[0].id();
                    view.toggle_device_bypass(device);
                    assert!(view.recording.console_automation.has_latched());
                    assert!(view.writing_track_automation(track));
                    started = true;
                } else if started && !flushed && (clock.arrangement_frame == 384 || switching) {
                    if toggle {
                        if !switching {
                            view.toggle_loop();
                            switching = true;
                            return false;
                        }
                        if view.pending_recording_loop_toggle()
                            || clock.arrangement_frame <= 768
                            || view.current_pass_clock().is_none()
                        {
                            return false;
                        }
                        assert!(
                            !view
                                .state
                                .as_ref()
                                .unwrap()
                                .project
                                .loop_region()
                                .unwrap()
                                .enabled()
                        );
                        if reversed.is_none() {
                            view.toggle_mute(track);
                            assert!(view.error.is_none(), "mute: {:?}", view.error);
                            let device =
                                view.state.as_ref().unwrap().project.main_devices()[0].id();
                            view.toggle_device_bypass(device);
                            assert!(view.error.is_none(), "bypass: {:?}", view.error);
                            reversed = Some(clock.arrangement_frame);
                            return false;
                        }
                    }
                    if clock_gap {
                        view.audio_status()
                            .unwrap()
                            .applied_revision
                            .store(clock.audio_revision + 1, Release);
                        assert!(view.current_pass_clock().is_none());
                        view.project_generation += 1;
                        assert!(view.previous_switch_clock().is_none());
                        view.project_generation -= 1;
                        let status = view.audio_status().unwrap();
                        let epoch = status.transport_epoch.load(Acquire);
                        status.transport_epoch.store(epoch + 1, Release);
                        assert!(view.previous_switch_clock().is_none());
                        status.transport_epoch.store(epoch, Release);
                    }
                    view.toggle_normal_record();
                    if clock_gap {
                        view.audio_status()
                            .unwrap()
                            .applied_revision
                            .store(clock.audio_revision, Release);
                    }
                    assert!(view.error.is_none(), "{:?}", view.error);
                    assert!(view.automation_record_enabled());
                    assert!(!view.automation_record_active());
                    assert!(!view.recording.console_automation.has_latched());
                    view.stop();
                    assert!(!view.writing_track_automation(track));
                    flushed = true;
                }
                let project = &view.state.as_ref().unwrap().project;
                let lane = project.track(track).unwrap().mute_lane();
                if !flushed || clock.playing || lane.is_empty() {
                    return false;
                }
                let bypass = project.main_devices()[0]
                    .automation_target(DeviceAutomationTarget::HostBypass)
                    .unwrap();
                let points = if let Some(frame) = reversed {
                    [
                        (255, 0.0),
                        (256, 1.0),
                        (383, 1.0),
                        (384, 1.0),
                        (639, 1.0),
                        (768, 1.0),
                        (frame - 1, 1.0),
                        (frame, 0.0),
                    ]
                } else {
                    [
                        (255, 0.0),
                        (256, 1.0),
                        (383, 1.0),
                        (384, 0.0),
                        (639, 0.0),
                        (640, 1.0),
                        (767, 1.0),
                        (768, 0.0),
                    ]
                };
                for (frame, value) in points {
                    let beat = project.tempo_map().frame_to_beat(frame).unwrap();
                    assert_eq!(lane.value_at(beat), Some(value), "mute at frame {frame}");
                    assert_eq!(
                        bypass.value_at(beat).map(|v| v.get()).unwrap_or(0.0),
                        value,
                        "bypass at frame {frame}"
                    );
                }
                true
            });
            if done {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "loop recording timed out: started={started}, flushed={flushed}"
            );
            std::thread::yield_now();
        }
        fixture.finish(cx);
    }

    #[cfg(feature = "ui-test-support")]
    #[gpui::test]
    fn latched_switches_reverse_the_reading_lane_then_the_last_click(
        cx: &mut gpui::TestAppContext,
    ) {
        use hex_lattice_contract::{DeviceAutomationTarget, NativeDeviceMetadata};
        use hex_project::{
            AutomationCommand, AutomationInterpolation, AutomationPoint, AutomationValue, BeatTime,
            MixerAutomationPoint, TrackCommand,
        };
        let target = DeviceAutomationTarget::HostBypass;
        let mut fixture = super::super::worker_ui_fixture::open_with_setup(
            cx,
            false,
            true,
            None,
            false,
            |edit| {
                let project = edit(Command::from(TrackCommand::AddTrack {
                    name: "test".into(),
                }));
                let track = project.tracks()[0].id();
                let project = edit(Command::from(
                    hex_project::DeviceCommand::InsertMainDevice {
                        before: None,
                        state: hex_devices::utility::UTILITY_DEFINITION
                            .default_state()
                            .unwrap(),
                    },
                ));
                let device = project.main_devices()[0].id();
                let points = [
                    (BeatTime::ZERO, 0.0),
                    (project.tempo_map().frame_to_beat(128).unwrap(), 1.0),
                ];
                edit(Command::from(AutomationCommand::SetTrackMixerAutomation {
                    track,
                    target: MixerLaneTarget::Mute,
                    points: points
                        .map(|(beat, value)| MixerAutomationPoint {
                            beat,
                            value,
                            outgoing: AutomationInterpolation::Step,
                        })
                        .into(),
                }));
                edit(Command::from(
                    AutomationCommand::ReplaceDeviceAutomationTarget {
                        device,
                        target,
                        points: points
                            .map(|(beat, value)| AutomationPoint {
                                beat,
                                value: AutomationValue::new(value).unwrap(),
                                outgoing: AutomationInterpolation::Step,
                            })
                            .into(),
                    },
                ));
            },
        );
        let editor = fixture.editor.clone();
        editor.update(cx, |view, _| {
            view.recording.console_automation.style = AutomationWriteStyle::Latch;
            view.toggle_play();
        });
        let deadline = crate::test_wait::hang_deadline();
        let mut clicks = 0;
        let mut final_frame = 0;
        while clicks < 3 {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
            editor.update(cx, |view, cx| {
                view.tick(cx);
                assert!(view.error.is_none(), "{:?}", view.error);
                if view
                    .current_pass_clock()
                    .is_none_or(|clock| clock.content_frame < 192)
                {
                    return;
                }
                if clicks == 0 {
                    view.recording.mode.set_normal_record(true);
                    view.toggle_automation_record();
                }
                let project = &view.state.as_ref().unwrap().project;
                let track = project.tracks()[0].id();
                let device = project.main_devices()[0].id();
                view.toggle_mute(track);
                view.toggle_device_bypass(device);
                let state = &view.recording.console_automation;
                let mute = state.latched_value(AutomationPassLaneKey::TrackMixer {
                    track,
                    target: MixerLaneTarget::Mute,
                });
                let bypass =
                    state.latched_value(AutomationPassLaneKey::NativeDevice { device, target });
                assert_eq!([mute, bypass], [Some((clicks % 2) as f32); 2]);
                clicks += 1;
                if clicks == 3 {
                    final_frame = view.current_pass_clock().unwrap().content_frame;
                    // Stop recording before another callback advances the clock.
                    view.toggle_normal_record();
                    assert!(view.error.is_none(), "{:?}", view.error);
                    assert!(!view.recording.console_automation.has_latched());
                }
            });
            assert!(
                std::time::Instant::now() < deadline,
                "switch recording timed out"
            );
            std::thread::yield_now();
        }
        loop {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
            let done = editor.update(cx, |view, cx| {
                view.tick(cx);
                assert!(view.error.is_none(), "{:?}", view.error);
                if view.worker_requests_pending != 0 || !view.pending_requests.is_empty() {
                    return false;
                }
                let project = &view.state.as_ref().unwrap().project;
                let mute = project.tracks()[0].mute_lane();
                let bypass = project.main_devices()[0].automation_target(target).unwrap();
                for (frame, value) in [
                    (final_frame - 1, 1.0),
                    (final_frame, 0.0),
                    (final_frame + 1, 1.0),
                ] {
                    let beat = project.tempo_map().frame_to_beat(frame).unwrap();
                    assert_eq!(mute.value_at(beat), Some(value), "mute at {frame}");
                    assert_eq!(
                        bypass.value_at(beat).unwrap().get(),
                        value,
                        "bypass at {frame}"
                    );
                }
                true
            });
            if done {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "switch commit timed out"
            );
            std::thread::yield_now();
        }
        fixture.finish(cx);
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod project_style_tests {
    use super::*;
    use crate::editor::midi_canvas::creation_tests::{fixture, pump};
    use gpui::{Entity, Modifiers, TestAppContext, VisualTestContext};
    use hex_project::AutomationWriteStyle::{Latch, Touch};

    fn click_mode(visual: &mut VisualTestContext, editor: &Entity<EditorView>) {
        let button = visual.debug_bounds("transport-automation-mode").unwrap();
        visual.simulate_click(button.center(), Modifiers::default());
        pump(editor, visual);
    }

    fn send(visual: &mut VisualTestContext, editor: &Entity<EditorView>, request: Request) {
        editor.update(&mut *visual, |view, _| assert!(view.enqueue(request)));
        pump(editor, visual);
    }

    fn assert_style(
        visual: &mut VisualTestContext,
        editor: &Entity<EditorView>,
        style: AutomationWriteStyle,
    ) {
        editor.read_with(&*visual, |view, _| {
            assert!(view.error.is_none(), "{:?}", view.error);
            assert_eq!(view.recording.console_automation.style, style);
            let project = &view.state.as_ref().unwrap().project;
            assert_eq!(project.automation_write_style(), style);
        });
    }

    #[gpui::test]
    fn transport_mode_is_saved_with_each_project(cx: &mut TestAppContext) {
        let (mut visual, editor, environment, _) = fixture(cx);
        let visual = &mut visual;
        let could_undo = editor.read_with(&*visual, |v, _| v.state.as_ref().unwrap().can_undo);
        assert_style(visual, &editor, Touch);
        let touch = environment.root().join("touch.hex");
        send(visual, &editor, Request::SaveNew(touch.clone()));

        click_mode(visual, &editor);
        assert_style(visual, &editor, Latch);
        editor.read_with(&*visual, |view, _| {
            let state = view.state.as_ref().unwrap();
            assert!(state.unsaved);
            assert_eq!(state.can_undo, could_undo);
        });
        let latch = environment.root().join("latch.hex");
        send(visual, &editor, Request::SaveNew(latch.clone()));

        for (path, style) in [(touch, Touch), (latch, Latch)] {
            send(visual, &editor, Request::Open(path));
            assert_style(visual, &editor, style);
        }
        editor.update(&mut *visual, |view, _| {
            view.recording.mode.set_normal_record(true);
            view.toggle_automation_record();
            assert_eq!(view.automation_write_mode(), Some(AutomationMode::Latch));
        });
    }
}
