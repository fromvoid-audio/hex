//! Global transport automation write style and live pass coordination.
use super::EditorView;
use super::waveform::toggle_button_with_style;
use crate::theme;
use gpui::{Context, Div, Stateful, prelude::*, px};
use hex_project::{AutomationMode, DeviceId, MixerLaneTarget, TrackId};
use hex_session::automation_pass::{
    AutomationPassClock, AutomationPassCoordinator, AutomationPassEvent, AutomationPassLaneKey,
    PassProvenance,
};
use std::collections::BTreeMap;
use std::sync::atomic::Ordering::Acquire;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum WriteStyle {
    #[default]
    Touch,
    Latch,
}

/// Control-side console automation pass state owned by [`super::domains::RecordingState`].
#[derive(Default)]
pub(in crate::editor) struct ConsoleAutomationState {
    pub(in crate::editor) pass: AutomationPassCoordinator,
    /// Last live/latched display value per lane so controls remain highlighted
    /// at their latched value after mouse-up until Stop or mode switch.
    pub(in crate::editor) latched_values: BTreeMap<AutomationPassLaneKey, f32>,
    style: WriteStyle,
    next_sequence: u64,
}

impl ConsoleAutomationState {
    pub(in crate::editor) fn is_active(&self) -> bool {
        self.pass.is_active() || !self.latched_values.is_empty()
    }

    pub(in crate::editor) fn has_latched(&self) -> bool {
        self.pass.has_latched_lanes() || !self.latched_values.is_empty()
    }

    pub(in crate::editor) fn latched_value(&self, key: AutomationPassLaneKey) -> Option<f32> {
        self.latched_values.get(&key).copied()
    }

    pub(in crate::editor) fn is_lane_latched(&self, key: AutomationPassLaneKey) -> bool {
        self.pass.is_lane_latched(key) || self.latched_values.contains_key(&key)
    }

    pub(in crate::editor) fn clear(&mut self) {
        self.pass.clear();
        self.latched_values.clear();
    }

    fn next_seq(&mut self) -> u64 {
        self.next_sequence = self.next_sequence.saturating_add(1).max(1);
        self.next_sequence
    }
}

impl EditorView {
    pub(super) fn automation_write_mode(&self) -> Option<AutomationMode> {
        self.automation_record_enabled()
            .then_some(match self.recording.console_automation.style {
                WriteStyle::Touch => AutomationMode::Touch,
                WriteStyle::Latch => AutomationMode::Latch,
            })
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

    fn current_pass_clock(&self) -> Option<AutomationPassClock> {
        let status = self.audio_status()?;
        if !status.playing.load(Acquire) {
            return None;
        }
        let content_frame = status.audible_position.load(Acquire);
        let performance_frame = status.performance_frame.load(Acquire);
        Some(AutomationPassClock {
            performance_frame: performance_frame.max(content_frame),
            content_frame,
            loop_pass: 0,
        })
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
            WriteStyle::Touch => ("touch", "write until release · click for latch"),
            WriteStyle::Latch => ("latch", "hold after release until stop · click for touch"),
        };
        let mut style = theme::action_style(theme);
        if self.recording.console_automation.has_latched() {
            style.text = theme::color_in(theme, theme::PaletteRole::WarmAccent);
        }
        toggle_button_with_style(label, tooltip, ("transport-automation-mode", 0), style)
            .debug_selector(|| "transport-automation-mode".into())
            .h(px(18.0))
            .px(px(5.0))
            .text_size(px(10.0))
            .flex_shrink_0()
            .on_click(cx.listener(|view, _, _, cx| {
                cx.stop_propagation();
                view.finish_automation_pass_before_stop();
                let style = &mut view.recording.console_automation.style;
                *style = match style {
                    WriteStyle::Touch => WriteStyle::Latch,
                    WriteStyle::Latch => WriteStyle::Touch,
                };
                cx.notify();
            }))
    }

    /// Attempt to route a live Track Mute button click into active Touch/Latch
    /// automation capture instead of mutating static track mute directly.
    /// Returns `true` when captured as live automation.
    pub(in crate::editor) fn try_record_live_mute_toggle(
        &mut self,
        track: TrackId,
        next_muted: bool,
    ) -> bool {
        let key = AutomationPassLaneKey::TrackMixer {
            track,
            target: MixerLaneTarget::Mute,
        };
        self.record_automation_toggle(key, next_muted)
    }

    /// Attempt to route a live Device `HostBypass` toggle into active Touch/Latch
    /// automation capture on its owning Track, Return, or Main.
    /// Returns `true` when captured as live automation.
    pub(in crate::editor) fn try_record_live_device_bypass_toggle(
        &mut self,
        device: DeviceId,
        next_bypassed: bool,
    ) -> bool {
        let key = AutomationPassLaneKey::NativeDevice {
            device,
            target: hex_lattice_contract::DeviceAutomationTarget::HostBypass,
        };
        self.record_automation_toggle(key, next_bypassed)
    }

    fn record_automation_toggle(&mut self, key: AutomationPassLaneKey, enabled: bool) -> bool {
        let Some(mode) = self.automation_write_mode() else {
            return false;
        };
        let Some(clock) = self.current_pass_clock() else {
            return false;
        };
        let Some(provenance) = self.current_pass_provenance() else {
            return false;
        };
        let Some(project) = self.state.as_ref().map(|s| s.project.clone()) else {
            return false;
        };
        let value = if enabled { 1.0 } else { 0.0 };
        let seq = self.recording.console_automation.next_seq();
        let event = AutomationPassEvent {
            sequence: seq,
            clock,
            value,
        };
        if self
            .recording
            .console_automation
            .pass
            .begin_lane_with_mode(&project, provenance, key, event, mode)
            .is_err()
        {
            return false;
        }
        if mode.holds_after_release() {
            let _ = self
                .recording
                .console_automation
                .pass
                .release_lane(&project, key, clock);
            self.recording
                .console_automation
                .latched_values
                .insert(key, value);
        } else {
            // Touch toggle writes a brief step impulse and commits cleanly.
            let end = AutomationPassClock {
                performance_frame: clock.performance_frame.saturating_add(1),
                content_frame: clock.content_frame.saturating_add(1),
                loop_pass: clock.loop_pass,
            };
            if let Ok(Some(commit)) = self
                .recording
                .console_automation
                .pass
                .release_lane(&project, key, end)
                && !commit.is_empty()
                && let Some(state) = self.state.as_ref()
            {
                let _ = self.enqueue(hex_session::service::Request::CommitAutomationPass {
                    project_generation: self.project_generation,
                    revision: state.revision,
                    pass: commit,
                });
            }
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
        let project = state.project.clone();
        let revision = state.revision;
        let end = self.current_pass_clock().unwrap_or(AutomationPassClock {
            performance_frame: 1,
            content_frame: 1,
            loop_pass: 0,
        });

        self.recording.console_automation.latched_values.clear();
        let Ok(commit) = self.recording.console_automation.pass.flush_all(
            &project,
            end,
            hex_preferences::WriteEndBehavior::StayInWrite,
        ) else {
            return false;
        };
        if commit.is_empty() {
            return false;
        }
        self.enqueue(hex_session::service::Request::CommitAutomationPass {
            project_generation: self.project_generation,
            revision,
            pass: commit,
        })
    }

    /// Graceful flush-before-stop hook called by transport Stop/Pause/Seek:
    /// flushes any active Touch/Latch console pass cleanly before transport
    /// teardown so recorded moves commit instead of being cancelled/discarded.
    pub(in crate::editor) fn finish_automation_pass_before_stop(&mut self) -> bool {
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
            return false;
        }
        self.flush_all_automation_pass() || has_audio_active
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
        state.latched_values.insert(key, 1.0);
        assert!(state.is_active());
        assert!(state.has_latched());
        assert!(state.is_lane_latched(key));
        assert_eq!(state.latched_value(key), Some(1.0));
        state.clear();
        assert!(!state.is_active());
        assert_eq!(state.latched_value(key), None);
    }
}
