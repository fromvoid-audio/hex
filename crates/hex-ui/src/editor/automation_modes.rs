//! Console automation modes UI (`off` / `read` / `touch` / `latch` / `write`),
//! live Latch/Write pass tracking, latched visual feedback, and graceful
//! flush-before-stop coordination for Arrangement, Console, Transport, and
//! Device Panels.
use super::EditorView;
use super::waveform::toggle_button_with_style;
use crate::theme;
use gpui::{Context, Div, ElementId, Pixels, Point, Stateful, div, prelude::*, px, rgb};
use hex_project::{
    AutomationCommand, AutomationMode, AutomationModeOwner, Command, DeviceId, MixerLaneTarget,
    TrackId,
};
use hex_session::automation_pass::{
    AutomationPassClock, AutomationPassCoordinator, AutomationPassEvent, AutomationPassLaneKey,
    PassProvenance,
};
use std::collections::BTreeMap;
use std::sync::atomic::Ordering::Acquire;

/// Open mode-picker menu state anchored to a clicked mode pill.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::editor) struct AutomationModeMenu {
    pub(in crate::editor) owner: AutomationModeOwner,
    pub(in crate::editor) anchor: Point<Pixels>,
}

/// Control-side console automation pass state owned by [`super::domains::RecordingState`].
#[derive(Default)]
pub(in crate::editor) struct ConsoleAutomationState {
    pub(in crate::editor) pass: AutomationPassCoordinator,
    /// Last live/latched display value per lane so controls remain highlighted
    /// at their latched value after mouse-up until Stop or mode switch.
    pub(in crate::editor) latched_values: BTreeMap<AutomationPassLaneKey, f32>,
    pub(in crate::editor) menu: Option<AutomationModeMenu>,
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
        self.menu = None;
    }

    fn next_seq(&mut self) -> u64 {
        self.next_sequence = self.next_sequence.saturating_add(1).max(1);
        self.next_sequence
    }
}

/// Semantic `(background, text, border)` palette colors for each console automation mode.
pub(in crate::editor) fn mode_colors(
    active_theme: theme::ActiveTheme,
    mode: AutomationMode,
    latched_highlight: bool,
) -> (u32, u32, u32) {
    let border = if latched_highlight {
        theme::color_in(active_theme, theme::PaletteRole::WarmAccent)
    } else {
        theme::control_style(active_theme).border
    };
    match mode {
        AutomationMode::Off => (
            theme::color_in(active_theme, theme::PaletteRole::Surface),
            theme::color_in(active_theme, theme::PaletteRole::Muted),
            border,
        ),
        AutomationMode::Read => (
            theme::color_in(active_theme, theme::PaletteRole::Raised),
            theme::color_in(active_theme, theme::PaletteRole::Text),
            border,
        ),
        AutomationMode::Touch => (
            theme::color_in(active_theme, theme::PaletteRole::Primary),
            theme::color_in(active_theme, theme::PaletteRole::Background),
            border,
        ),
        AutomationMode::Latch => (
            theme::color_in(active_theme, theme::PaletteRole::WarmAccent),
            theme::color_in(active_theme, theme::PaletteRole::Background),
            border,
        ),
        AutomationMode::Write => (
            theme::color_in(active_theme, theme::PaletteRole::Recording),
            theme::color_in(active_theme, theme::PaletteRole::Background),
            border,
        ),
    }
}

fn pill_element_id(owner: AutomationModeOwner, compact: bool) -> (&'static str, u64) {
    match (owner, compact) {
        (AutomationModeOwner::Track(id), false) => ("automation-mode-track", id.value()),
        (AutomationModeOwner::Track(id), true) => ("automation-mode-track-console", id.value()),
        (AutomationModeOwner::Return(id), false) => ("automation-mode-return", id.value()),
        (AutomationModeOwner::Return(id), true) => ("automation-mode-return-console", id.value()),
        (AutomationModeOwner::Main, false) => ("automation-mode-main", 0),
        (AutomationModeOwner::Main, true) => ("automation-mode-main-console", 0),
    }
}

fn pill_selector(owner: AutomationModeOwner, compact: bool) -> String {
    let suffix = if compact { "-console" } else { "" };
    match owner {
        AutomationModeOwner::Track(id) => {
            format!("automation-mode-track-{}{suffix}", id.value())
        }
        AutomationModeOwner::Return(id) => {
            format!("automation-mode-return-{}{suffix}", id.value())
        }
        AutomationModeOwner::Main => format!("automation-mode-main{suffix}"),
    }
}

impl EditorView {
    /// Read the canonical console [`AutomationMode`] for `owner` (`Read` if unavailable).
    pub(in crate::editor) fn owner_automation_mode(
        &self,
        owner: AutomationModeOwner,
    ) -> AutomationMode {
        self.state
            .as_ref()
            .and_then(|state| state.project.automation_mode(owner))
            .unwrap_or(AutomationMode::Read)
    }

    /// Resolve the active writing [`AutomationMode`] for `owner` during playback,
    /// honoring `PlaybackPreferences::automation_follows_transport_record` and
    /// preserving legacy armed-track automation record compatibility.
    pub(in crate::editor) fn owner_writes_automation(
        &self,
        owner: AutomationModeOwner,
    ) -> Option<AutomationMode> {
        let mode = self.owner_automation_mode(owner);
        if mode.is_writing() {
            if self
                .settings
                .playback
                .preferences
                .automation_follows_transport_record
                && !self.normal_record_active()
            {
                return None;
            }
            return Some(mode);
        }
        if mode == AutomationMode::Read
            && self.automation_record_active()
            && let AutomationModeOwner::Track(track) = owner
            && self.is_track_armed(track)
        {
            return Some(AutomationMode::Touch);
        }
        None
    }

    /// Resolve the active writing [`AutomationMode`] for any device (effect,
    /// instrument, MIDI processor, or VST3) owned by a Track, Return, Main, or Source.
    pub(in crate::editor) fn device_writes_live_automation(
        &self,
        device: DeviceId,
    ) -> Option<AutomationMode> {
        let project = &self.state.as_ref()?.project;
        let owner = AutomationPassLaneKey::NativeDevice {
            device,
            target: hex_lattice_contract::DeviceAutomationTarget::HostBypass,
        }
        .owner_in_project(project)?;
        self.owner_writes_automation(owner)
    }

    /// True when any Track, Return, or Main in the current project has a writing
    /// console automation mode (`Touch`, `Latch`, or `Write`).
    pub(in crate::editor) fn any_owner_writing_automation(&self) -> bool {
        self.state
            .as_ref()
            .is_some_and(|state| state.project.has_writing_automation_modes())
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

    /// Compact lowercase automation mode pill (`off`/`read`/`touch`/`latch`/`write`)
    /// rendered in Arrangement headers and Console channel strips.
    pub(in crate::editor) fn automation_mode_pill(
        &self,
        owner: AutomationModeOwner,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        let mode = self.owner_automation_mode(owner);
        let has_latched = self
            .recording
            .console_automation
            .pass
            .has_writing_lanes_for_owner(owner);
        let (bg, fg, border) = mode_colors(active_theme, mode, has_latched);
        let selector = pill_selector(owner, compact);
        let tooltip = match mode {
            AutomationMode::Off => "automation off · ignores authored lanes · click to change",
            AutomationMode::Read => "automation read · plays authored lanes · click to change",
            AutomationMode::Touch => {
                "automation touch · writes while touched, rejoins on release · click to change"
            }
            AutomationMode::Latch => {
                "automation latch · holds value after release until stop · click to change"
            }
            AutomationMode::Write => {
                "automation write · overwrites on play, auto-drops after pass · click to change"
            }
        };
        let mut pill = toggle_button_with_style(
            mode.label(),
            tooltip,
            pill_element_id(owner, compact),
            theme::action_style(active_theme).with_state_colors(bg, fg),
        )
        .debug_selector(move || selector.clone())
        .h(px(14.0))
        .px(px(if compact { 3.0 } else { 4.0 }))
        .text_size(px(9.0))
        .border_1()
        .border_color(rgb(border))
        .flex_shrink_0()
        .on_click(cx.listener(move |view, event: &gpui::ClickEvent, _, cx| {
            cx.stop_propagation();
            if view
                .recording
                .console_automation
                .menu
                .is_some_and(|menu| menu.owner == owner)
            {
                view.recording.console_automation.menu = None;
            } else {
                view.recording.console_automation.menu = Some(AutomationModeMenu {
                    owner,
                    anchor: event.position(),
                });
            }
            cx.notify();
        }));
        if compact {
            pill = pill.min_w(px(32.0));
        } else {
            pill = pill.min_w(px(34.0));
        }
        pill
    }

    /// Floating lowercase 5-mode popup menu (`off`/`read`/`touch`/`latch`/`write`)
    /// anchored to the clicked automation mode pill.
    pub(in crate::editor) fn automation_mode_menu_overlay(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let menu = self.recording.console_automation.menu?;
        let active_theme = theme::ActiveTheme::get(cx);
        let current = self.owner_automation_mode(menu.owner);
        let surface = theme::color_in(active_theme, theme::PaletteRole::Surface);
        let border = theme::color_in(active_theme, theme::PaletteRole::Border);
        let hover = theme::color_in(active_theme, theme::PaletteRole::Hover);
        let text = theme::color_in(active_theme, theme::PaletteRole::Text);

        let mut list = div()
            .id("automation-mode-menu-panel")
            .debug_selector(|| "automation-mode-menu-panel".into())
            .absolute()
            .left(menu.anchor.x)
            .top(menu.anchor.y + px(4.0))
            .w(px(110.0))
            .flex()
            .flex_col()
            .gap(px(1.0))
            .p(px(3.0))
            .bg(rgb(surface))
            .border_1()
            .border_color(rgb(border))
            .on_click(|_, _, cx| cx.stop_propagation());

        for mode in AutomationMode::ALL {
            let (swatch_bg, _, _) = mode_colors(active_theme, mode, false);
            let is_current = mode == current;
            let owner = menu.owner;
            let item_id = format!("automation-mode-option-{}", mode.label());
            list = list.child(
                div()
                    .id(ElementId::Name(item_id.clone().into()))
                    .debug_selector(move || item_id.clone())
                    .h(px(20.0))
                    .px(px(5.0))
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .text_xs()
                    .text_color(rgb(text))
                    .cursor_pointer()
                    .hover(move |s| s.bg(rgb(hover)))
                    .child(
                        div()
                            .w(px(6.0))
                            .h(px(6.0))
                            .rounded(px(3.0))
                            .bg(rgb(swatch_bg)),
                    )
                    .child(div().flex_1().child(theme::text(mode.label())))
                    .children(is_current.then(|| theme::text("✓")))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        cx.stop_propagation();
                        view.recording.console_automation.menu = None;
                        view.set_owner_automation_mode(owner, mode, cx);
                    })),
            );
        }

        Some(
            div()
                .id("automation-mode-menu-backdrop")
                .debug_selector(|| "automation-mode-menu-backdrop".into())
                .absolute()
                .inset_0()
                .on_click(cx.listener(|view, _, _, cx| {
                    view.recording.console_automation.menu = None;
                    cx.notify();
                }))
                .child(list),
        )
    }

    /// Apply `mode` to `owner` (or to all multi-selected tracks when `owner` is
    /// part of a multi-track selection), flushing any open Latch/Write lanes for
    /// owners leaving a writing mode first.
    pub(in crate::editor) fn set_owner_automation_mode(
        &mut self,
        owner: AutomationModeOwner,
        mode: AutomationMode,
        cx: &mut Context<Self>,
    ) {
        let targets: Vec<AutomationModeOwner> = match owner {
            AutomationModeOwner::Track(track) => {
                let selected = self.selected_track_ids();
                if selected.len() > 1 && selected.contains(&track) {
                    selected
                        .into_iter()
                        .map(AutomationModeOwner::Track)
                        .collect()
                } else {
                    vec![owner]
                }
            }
            _ => vec![owner],
        };

        if !mode.is_writing() {
            for &target in &targets {
                if self
                    .recording
                    .console_automation
                    .pass
                    .has_writing_lanes_for_owner(target)
                {
                    let _ = self.flush_owner_automation_pass(target);
                }
            }
        }

        let command = if targets.len() > 1 {
            Command::from(AutomationCommand::SetAutomationModes {
                changes: targets.into_iter().map(|o| (o, mode)).collect(),
            })
        } else {
            Command::from(AutomationCommand::SetAutomationMode { owner, mode })
        };
        let _ = self.enqueue(hex_session::service::Request::Edit(command));
        cx.notify();
    }

    /// Flush any active console automation pass and return every writing Track,
    /// Return, and Main to `AutomationMode::Read` in one atomic history edit.
    pub(in crate::editor) fn set_all_writing_automation_modes_to_read(
        &mut self,
        cx: &mut Context<Self>,
    ) {
        let _ = self.flush_all_automation_pass();
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let mut changes = Vec::new();
        if state.project.main_automation_mode().is_writing() {
            changes.push((AutomationModeOwner::Main, AutomationMode::Read));
        }
        for bus in state.project.return_tracks() {
            if bus.automation_mode().is_writing() {
                changes.push((AutomationModeOwner::Return(bus.id()), AutomationMode::Read));
            }
        }
        for track in state.project.tracks() {
            if track.automation_mode().is_writing() {
                changes.push((AutomationModeOwner::Track(track.id()), AutomationMode::Read));
            }
        }
        if !changes.is_empty() {
            let _ = self.enqueue(hex_session::service::Request::Edit(Command::from(
                AutomationCommand::SetAutomationModes { changes },
            )));
        }
        cx.notify();
    }

    /// Compact global transport automation mode status / `read all` button
    /// sized identically to sibling transport controls so bar height never grows.
    pub(in crate::editor) fn transport_automation_mode_control(
        &self,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        let any_writing = self.any_owner_writing_automation();
        let any_latched = self.recording.console_automation.has_latched();
        let any_write_mode = self.state.as_ref().is_some_and(|state| {
            state.project.main_automation_mode() == AutomationMode::Write
                || state
                    .project
                    .return_tracks()
                    .iter()
                    .any(|b| b.automation_mode() == AutomationMode::Write)
                || state
                    .project
                    .tracks()
                    .iter()
                    .any(|t| t.automation_mode() == AutomationMode::Write)
        });
        let (label, tooltip, style) = if any_writing || any_latched {
            let role = if any_write_mode {
                theme::PaletteRole::Recording
            } else if any_latched {
                theme::PaletteRole::WarmAccent
            } else {
                theme::PaletteRole::Primary
            };
            let bg = theme::color_in(active_theme, role);
            let fg = theme::color_in(active_theme, theme::PaletteRole::Background);
            (
                "read all",
                "flush active automation and switch all writing tracks, returns, and main to read",
                theme::action_style(active_theme).with_state_colors(bg, fg),
            )
        } else {
            let mut style = theme::action_style(active_theme);
            style.text = theme::color_in(active_theme, theme::PaletteRole::Muted);
            (
                "read",
                "all automation modes in read/off · click any track, return, or main mode pill to enable touch, latch, or write",
                style,
            )
        };
        toggle_button_with_style(label, tooltip, ("transport-automation-read-all", 0), style)
            .debug_selector(|| "transport-automation-read-all".into())
            .h(px(18.0))
            .px(px(5.0))
            .text_size(px(10.0))
            .flex_shrink_0()
            .on_click(cx.listener(|view, _, _, cx| {
                cx.stop_propagation();
                if view.any_owner_writing_automation()
                    || view.recording.console_automation.is_active()
                {
                    view.set_all_writing_automation_modes_to_read(cx);
                }
            }))
    }

    /// Punch in all eligible Write-mode controls when playback starts.
    pub(in crate::editor) fn begin_write_mode_pass_if_needed(&mut self) {
        let Some(state) = self.state.as_ref() else {
            return;
        };
        if !state.project.has_writing_automation_modes() {
            return;
        }
        if self
            .settings
            .playback
            .preferences
            .automation_follows_transport_record
            && !self.normal_record_active()
        {
            return;
        }
        let Some(provenance) = self.current_pass_provenance() else {
            return;
        };
        let start_frame = self
            .audio_status()
            .map_or(0, |status| status.audible_position.load(Acquire));
        let perf_frame = self
            .audio_status()
            .map_or(start_frame, |status| status.performance_frame.load(Acquire))
            .max(start_frame);
        let clock = AutomationPassClock {
            performance_frame: perf_frame,
            content_frame: start_frame,
            loop_pass: 0,
        };
        if let Ok(punched) = self.recording.console_automation.pass.begin_write_pass(
            &state.project,
            provenance,
            clock,
        ) {
            for target in punched {
                self.recording
                    .console_automation
                    .latched_values
                    .insert(target.key, target.initial_value);
            }
        }
    }

    /// Attempt to route a live Track Mute button click into active Touch/Latch/Write
    /// automation capture instead of mutating static track mute directly.
    /// Returns `true` when captured as live automation.
    pub(in crate::editor) fn try_record_live_mute_toggle(
        &mut self,
        track: TrackId,
        next_muted: bool,
    ) -> bool {
        let owner = AutomationModeOwner::Track(track);
        let Some(mode) = self.owner_writes_automation(owner) else {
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
        let value = if next_muted { 1.0 } else { 0.0 };
        let key = AutomationPassLaneKey::TrackMixer {
            track,
            target: MixerLaneTarget::Mute,
        };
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
            .begin_lane(&project, provenance, key, event)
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

    /// Attempt to route a live Device `HostBypass` toggle into active Touch/Latch/Write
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
        let Some(project) = self.state.as_ref().map(|s| s.project.clone()) else {
            return false;
        };
        let Some(owner) = key.owner_in_project(&project) else {
            return false;
        };
        let Some(mode) = self.owner_writes_automation(owner) else {
            return false;
        };
        let Some(clock) = self.current_pass_clock() else {
            return false;
        };
        let Some(provenance) = self.current_pass_provenance() else {
            return false;
        };
        let value = if next_bypassed { 1.0 } else { 0.0 };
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
            .begin_lane(&project, provenance, key, event)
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

    /// Flush active/latched console automation lanes for a single `owner`
    /// (for example on mid-playback `Latch -> Read` mode switch), sending
    /// realtime `flush_owner` to `hex-audio` and committing in one atomic batch.
    pub(in crate::editor) fn flush_owner_automation_pass(
        &mut self,
        owner: AutomationModeOwner,
    ) -> bool {
        if let Some(audio) = self.audio.as_mut() {
            match owner {
                AutomationModeOwner::Track(id) => {
                    let _ = audio.control.gain_flush_owner(id.value());
                    let _ = audio.control.native_parameter_flush_owner(
                        hex_engine::ProcessorChainOwner::Track(id.value()),
                    );
                }
                AutomationModeOwner::Return(id) => {
                    let _ = audio.control.native_parameter_flush_owner(
                        hex_engine::ProcessorChainOwner::Return(id.value()),
                    );
                }
                AutomationModeOwner::Main => {
                    let _ = audio
                        .control
                        .native_parameter_flush_owner(hex_engine::ProcessorChainOwner::Main);
                }
            }
        }
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        let project = state.project.clone();
        let revision = state.revision;
        let end = self.current_pass_clock().unwrap_or(AutomationPassClock {
            performance_frame: 1,
            content_frame: 1,
            loop_pass: 0,
        });
        let keys_to_clear: Vec<AutomationPassLaneKey> = self
            .recording
            .console_automation
            .pass
            .active_lanes_for_owner(owner)
            .collect();
        for key in keys_to_clear {
            self.recording
                .console_automation
                .latched_values
                .remove(&key);
        }
        let Ok(commit) = self
            .recording
            .console_automation
            .pass
            .flush_owner(&project, owner, end)
        else {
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

    /// Flush all active/latched console automation lanes across every owner
    /// (sending coordinated `FlushAll` to `hex-audio` before transport stop/pause/seek),
    /// committing the entire flushed pass in one atomic Batch Undo step and
    /// applying `PlaybackPreferences::write_end_behavior` (default `Write -> Latch`).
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
        let write_end = self.settings.playback.preferences.write_end_behavior;
        self.recording.console_automation.latched_values.clear();
        let Ok(commit) = self
            .recording
            .console_automation
            .pass
            .flush_all(&project, end, write_end)
        else {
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
    /// flushes any active Touch/Latch/Write console pass cleanly before transport
    /// teardown so recorded moves commit instead of being cancelled/discarded.
    pub(in crate::editor) fn finish_automation_pass_before_stop(&mut self) -> bool {
        let has_write_owners = self.state.as_ref().is_some_and(|state| {
            state.project.main_automation_mode() == AutomationMode::Write
                || state
                    .project
                    .return_tracks()
                    .iter()
                    .any(|b| b.automation_mode() == AutomationMode::Write)
                || state
                    .project
                    .tracks()
                    .iter()
                    .any(|t| t.automation_mode() == AutomationMode::Write)
        });
        let has_audio_active = self.audio.as_ref().is_some_and(|audio| {
            audio.control.gain_active_count() > 0
                || audio.control.native_parameter_active_count() > 0
        });
        if !self.recording.console_automation.is_active() && !has_write_owners && !has_audio_active
        {
            return false;
        }
        self.flush_all_automation_pass()
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    #[test]
    fn mode_colors_are_distinct_across_all_five_modes() {
        let active = theme::ActiveTheme::default();
        let mut seen = Vec::new();
        for mode in AutomationMode::ALL {
            let (bg, fg, _) = mode_colors(active, mode, false);
            assert!(
                !seen.contains(&(bg, fg)),
                "mode {} must have distinct semantic colors",
                mode.label()
            );
            let min_ratio = if mode == AutomationMode::Write {
                3.0
            } else {
                4.5
            };
            assert!(
                theme::contrast_ratio(bg, fg) >= min_ratio,
                "mode {} must maintain legible foreground contrast (got {:.2})",
                mode.label(),
                theme::contrast_ratio(bg, fg)
            );
            seen.push((bg, fg));
        }
    }

    #[test]
    fn pill_selectors_are_lowercase_and_distinct_between_arrangement_and_console() {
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
        let hex_project::Created::ReturnTrack(r) = editor
            .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
                name: "r".into(),
            }))
            .unwrap()
        else {
            panic!("return");
        };
        let track = AutomationModeOwner::Track(t);
        let ret = AutomationModeOwner::Return(r);
        assert_eq!(
            pill_selector(track, false),
            format!("automation-mode-track-{}", t.value())
        );
        assert_eq!(
            pill_selector(track, true),
            format!("automation-mode-track-{}-console", t.value())
        );
        assert_eq!(
            pill_selector(ret, false),
            format!("automation-mode-return-{}", r.value())
        );
        assert_eq!(
            pill_selector(AutomationModeOwner::Main, false),
            "automation-mode-main"
        );
        assert_ne!(pill_element_id(track, false), pill_element_id(track, true));
    }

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
