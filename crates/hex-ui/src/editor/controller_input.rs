//! Optional controller selection and physical-note capture for step entry.
//! Expression and ordered hardware notes use the existing prepared host leases.
//! Held snapshots remain a separate step-entry query, never a live-note scheduler.
mod activity;
mod auto_map;
mod console_pads;
mod menu_ui;
mod monitoring;
#[cfg(all(test, feature = "ui-test-support"))]
#[path = "midi_pitch_feedback_ui_tests.rs"]
mod pitch_feedback_tests;
mod preferences;
mod routing;
mod selectors;
#[cfg(all(test, feature = "ui-test-support"))]
mod step_ui_tests;
#[cfg(all(test, not(feature = "ui-test-support")))]
mod tests;
#[cfg(all(test, feature = "ui-test-support"))]
mod ui_tests;

pub(super) use console_pads::ConsolePadMenuAction;

use super::EditorView;
use crate::theme;
use gpui::{
    AppContext, Context, Div, Entity, FocusHandle, MouseButton, Window, div, prelude::*, px, rgb,
};
use hex_engine::live_expression::LiveExpressionInput;
use hex_widgets::{Selector, SelectorChanged, SelectorConfig};
use std::sync::Arc;

const MPE_MEMBER_BEND_CHOICES: [u8; 6] = [1, 2, 12, 24, 48, 96];
const MPE_MASTER_BEND_CHOICES: [u8; 5] = [1, 2, 12, 24, 48];

#[derive(Default)]
pub(super) struct ControllerInput {
    mapping: auto_map::Mapping,
    preferences: preferences::Preferences,
    handle: Option<hex_midi::Handle>,
    ports: Vec<hex_midi::Port>,
    port_selector: Option<Entity<Selector>>,
    channel_selector: Option<Entity<Selector>>,
    mpe_zone_selector: Option<Entity<Selector>>,
    mpe_members_selector: Option<Entity<Selector>>,
    mpe_member_bend_selector: Option<Entity<Selector>>,
    mpe_master_bend_selector: Option<Entity<Selector>>,
    subscriptions: Vec<gpui::Subscription>,
    selected_port: Option<hex_midi::Port>,
    all_ports: bool,
    channel: u8,
    omni: bool,
    mpe_zone: Option<hex_preferences::MidiInputMpeZone>,
    mpe_member_channels: u8,
    mpe_member_bend_semitones: u8,
    mpe_master_bend_semitones: u8,
    target: Option<(u64, hex_project::TrackId, hex_project::DeviceId)>,
    input: Option<Arc<LiveExpressionInput>>,
    held_notes: Option<Arc<hex_midi::HeldNoteInput>>,
    tuning_input: Option<Arc<hex_engine::tuning_audition::TuningAuditionInput>>,
    note_delivery_fault: Option<Arc<std::sync::atomic::AtomicBool>>,
    step_owner: Option<(u64, hex_project::TrackId, hex_project::ClipId)>,
    live_owner: Option<(u64, hex_project::TrackId, hex_project::ClipId)>,
    live_floor: u64,
    live_computer_floor: u64,
    live_floor_pending: bool,
    displayed_notes: Option<hex_midi::HeldNotes>,
    step_floor: u64,
    step_floor_pending: bool,
    step_faulted: bool,
    connected: bool,
    connecting: bool,
    expression_prepared: bool,
    pub(super) wait_for_history: bool,
    expression_revision: Option<u64>,
    note_only: bool,
    note_only_state: Option<hex_lattice_contract::NativeDeviceState>,
    failed_expression_revision: Option<(u64, hex_project::TrackId, hex_project::DeviceId, u64)>,
    note_capture: Option<Arc<super::capture_midi::HardwareCapture>>,
    note_input: Option<(
        Arc<hex_live_input::ComputerKeyboardInput>,
        hex_live_input::LiveNoteActivation,
    )>,
    activation: u64,
    discovery: u64,
    /// The system's port list changed and has not been read yet.
    ports_stale: bool,
    /// The discovery that answers `ports_stale`; a route change must not drop it.
    port_change_discovery: Option<u64>,
    /// Earliest reconnect after a note-delivery fault, so repeated faults cannot spin.
    reconnect_at: Option<std::time::Instant>,
    blocked_for_streaming: bool,
    activity: activity::MidiActivityIndicator,
    pads: console_pads::ConsolePads,
    menu_focus: Option<FocusHandle>,
    previous_focus: Option<FocusHandle>,
}
impl ControllerInput {
    pub(super) fn missing_record_input(&self) -> bool {
        self.note_delivery_fault
            .as_ref()
            .is_some_and(|fault| fault.load(std::sync::atomic::Ordering::Acquire))
            || (self.selected_port.is_some() || self.all_ports)
                && (!self.connected || self.handle.is_none())
    }

    fn effective_mpe_member_channels(&self) -> u8 {
        if (1..=15).contains(&self.mpe_member_channels) {
            self.mpe_member_channels
        } else {
            15
        }
    }
    fn effective_mpe_member_bend(&self) -> u8 {
        if (1..=hex_midi::MAX_MPE_PITCH_BEND_SEMITONES).contains(&self.mpe_member_bend_semitones) {
            self.mpe_member_bend_semitones
        } else {
            hex_midi::DEFAULT_MPE_PITCH_BEND_SEMITONES
        }
    }
    fn effective_mpe_master_bend(&self) -> u8 {
        if (1..=hex_midi::MAX_MPE_MASTER_PITCH_BEND_SEMITONES)
            .contains(&self.mpe_master_bend_semitones)
        {
            self.mpe_master_bend_semitones
        } else {
            hex_midi::DEFAULT_MPE_MASTER_PITCH_BEND_SEMITONES
        }
    }
    fn mpe_config(&self) -> Result<Option<hex_midi::MpeConfig>, &'static str> {
        let Some(zone) = self.mpe_zone else {
            return Ok(None);
        };
        let mpe_zone = match zone.kind {
            hex_preferences::MidiInputMpeZoneKind::Lower => hex_midi::MpeZone::Lower {
                member_channels: zone.member_channels,
            },
            hex_preferences::MidiInputMpeZoneKind::Upper => hex_midi::MpeZone::Upper {
                member_channels: zone.member_channels,
            },
        };
        hex_midi::MpeConfig::with_ranges(
            mpe_zone,
            zone.member_pitch_bend_semitones,
            zone.master_pitch_bend_semitones,
        )
        .map(Some)
        .ok_or("mpe zone or pitch bend range is invalid")
    }
    fn mpe_zone_selector_index(&self) -> usize {
        match self.mpe_zone.map(|zone| zone.kind) {
            None => 0,
            Some(hex_preferences::MidiInputMpeZoneKind::Lower) => 1,
            Some(hex_preferences::MidiInputMpeZoneKind::Upper) => 2,
        }
    }
    fn mpe_members_selector_index(&self) -> usize {
        let count = self
            .mpe_zone
            .map(|zone| zone.member_channels)
            .unwrap_or_else(|| self.effective_mpe_member_channels())
            .clamp(1, 15);
        usize::from(count - 1)
    }
    fn mpe_member_bend_selector_index(&self) -> usize {
        let st = self
            .mpe_zone
            .map(|zone| zone.member_pitch_bend_semitones)
            .unwrap_or_else(|| self.effective_mpe_member_bend());
        MPE_MEMBER_BEND_CHOICES
            .iter()
            .position(|&choice| choice == st)
            .unwrap_or(4)
    }
    fn mpe_master_bend_selector_index(&self) -> usize {
        let st = self
            .mpe_zone
            .map(|zone| zone.master_pitch_bend_semitones)
            .unwrap_or_else(|| self.effective_mpe_master_bend());
        MPE_MASTER_BEND_CHOICES
            .iter()
            .position(|&choice| choice == st)
            .unwrap_or(1)
    }
    fn mpe_zone_summary(&self) -> Option<String> {
        let zone = self.mpe_zone?;
        if self.mpe_config().is_err() {
            return Some("mpe zone invalid · check member count and bend ranges".into());
        }
        let n = zone.member_channels;
        match zone.kind {
            hex_preferences::MidiInputMpeZoneKind::Lower => {
                let end = 1 + n;
                if n == 1 {
                    Some("lower zone · master ch 1 · member ch 2".into())
                } else {
                    Some(format!("lower zone · master ch 1 · members ch 2–{end}"))
                }
            }
            hex_preferences::MidiInputMpeZoneKind::Upper => {
                let start = 16 - n;
                if n == 1 {
                    Some("upper zone · master ch 16 · member ch 15".into())
                } else {
                    Some(format!("upper zone · master ch 16 · members ch {start}–15"))
                }
            }
        }
    }
    fn has_selected_ports(&self) -> bool {
        self.selected_port.is_some() || (self.all_ports && !self.ports.is_empty())
    }
    fn active_ports(&self) -> Vec<hex_midi::Port> {
        if self.all_ports {
            self.ports
                .iter()
                .take(hex_midi::MAX_AGGREGATED_PORTS)
                .cloned()
                .collect()
        } else {
            self.selected_port.iter().cloned().collect()
        }
    }
    fn channel_filter(&self) -> hex_midi::ChannelFilter {
        if self.omni {
            hex_midi::ChannelFilter::Omni
        } else {
            hex_midi::ChannelFilter::Single(self.channel)
        }
    }
    fn channel_selector_index(&self) -> usize {
        if self.omni {
            16
        } else {
            usize::from(self.channel)
        }
    }
    fn port_selector_index(&self) -> usize {
        if self.all_ports && !self.ports.is_empty() {
            self.ports.len() + 1
        } else {
            self.selected_port
                .as_ref()
                .and_then(|selected| self.ports.iter().position(|port| port.id == selected.id))
                .map_or(0, |index| index + 1)
        }
    }
    fn clear_selection(&mut self) {
        self.selected_port = None;
        self.all_ports = false;
    }
    fn connection_event(
        &mut self,
        activation: u64,
        result: Result<bool, String>,
    ) -> Option<String> {
        if activation != self.activation {
            return None;
        }
        self.connecting = false;
        match result {
            Ok(connected) => {
                self.connected = connected;
                if connected {
                    self.step_faulted = false;
                }
                None
            }
            Err(error) => {
                self.cancel();
                self.step_faulted = true;
                self.clear_selection();
                Some(error)
            }
        }
    }
    fn discard_step_prefix(&mut self) {
        self.step_floor_pending = true;
        if let Some(notes) = &self.held_notes
            && let hex_midi::HeldNotesRead::Snapshot(notes) = notes.read()
        {
            self.step_floor = notes.through();
            self.step_floor_pending = false;
        }
    }
    fn discard_live_prefix(&mut self) {
        self.live_floor_pending = true;
        if let Some(input) = &self.held_notes
            && let hex_midi::HeldNotesRead::Snapshot(notes) = input.read()
        {
            self.live_floor = notes.through();
            self.live_floor_pending = false;
        }
    }
    // Idle polling must not invalidate port discovery or send repeated disconnects.
    fn cancel_active_route(&mut self) -> bool {
        if self.target.is_none()
            && self.input.is_none()
            && self.held_notes.is_none()
            && self.note_input.is_none()
        {
            return false;
        }
        self.cancel();
        true
    }

    fn cancel(&mut self) {
        self.connecting = false;
        if let Some(input) = self.tuning_input.take() {
            input.cancel();
        }
        self.expression_prepared = false;
        self.expression_revision = None;
        self.note_only = false;
        self.note_only_state = None;
        if let Some(capture) = self.note_capture.take() {
            capture.close();
        }
        if let Some((input, activation)) = self.note_input.take()
            && let Some(notes) = input.live_notes()
        {
            let _ = notes.cancel_activation(activation);
        }
        self.step_owner = None;
        self.live_owner = None;
        self.live_floor = 0;
        self.live_floor_pending = false;
        self.displayed_notes = None;
        self.step_floor = 0;
        self.step_floor_pending = false;
        if let Some(input) = self.input.take() {
            input.cancel();
        }
        self.note_delivery_fault = None;
        if let Some(notes) = self.held_notes.take() {
            notes.cancel();
        }
        self.target = None;
        // Exhaustion forbids another activation; stale results remain ignored.
        self.discovery = self.discovery.saturating_add(1);
        let previous_activation = self.activation;
        self.activation = self.activation.saturating_add(1);
        self.connected = false;
        if let Some(handle) = &self.handle {
            let _ = handle.send(hex_midi::Command::Disconnect {
                activation: previous_activation,
            });
        }
    }
}
impl Drop for ControllerInput {
    fn drop(&mut self) {
        self.cancel();
    }
}
