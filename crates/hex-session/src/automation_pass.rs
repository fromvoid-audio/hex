//! Multi-lane console Touch, Latch, and Write automation pass coordinator.
//!
//! Coordinates concurrent mixer (`Gain`, `Balance`, `Mute`, `Send`), native
//! device/host (`Parameter`, `HostInputGain`, `HostOutputGain`, `HostBypass`),
//! and VST3 parameter recording passes across Tracks, Returns, and Main.
//!
//! - **Touch**: releases back to the underlying curve on pointer up and commits
//!   immediately.
//! - **Latch**: holds each touched control's value after pointer release until
//!   Stop/Pause/Seek, an explicit flush, or a mid-playback mode change, then
//!   commits every flushed lane in one atomic `Editor::execute_many_prepared`
//!   Undo/Redo step.
//! - **Write**: punches in eligible/automated controls on Write-mode owners from
//!   playback start, continuously overwrites existing automation across the
//!   pass, and applies `WriteEndBehavior` (default `SwitchToLatch`) on Stop or
//!   loop-pass completion.
use crate::gain_recording::{AppliedGain, GainTakeEnd, finish_mixer_take, finish_take};
use crate::{Session, SessionError, prepare_with_waveforms};
use hex_engine::{NativeParameterApplication, NativeParameterCapture};
use hex_lattice_contract::DeviceAutomationTarget;
use hex_preferences::WriteEndBehavior;
use hex_project::{
    AutomationCommand, AutomationMode, AutomationModeOwner, AutomationValue, Command,
    DeviceAutomationTouchSpan, DeviceAutomationTouchStep, DeviceId, DeviceOwner, GainTouchContext,
    MAX_DEVICE_AUTOMATION_TOUCH_SPANS, MAX_DEVICE_AUTOMATION_TOUCH_STEPS_PER_LANE, MixerLaneTarget,
    Project, ReturnId, TrackId,
};
use std::collections::BTreeMap;
use std::sync::Arc;

/// Maximum concurrent active/latched lanes tracked by a single automation pass.
pub const MAX_CONCURRENT_PASS_LANES: usize = 64;

/// Maximum events retained per lane in an in-memory multi-lane pass.
pub const MAX_EVENTS_PER_PASS_LANE: usize = 4_096;

/// Canonical identity for one automatable lane participating in a live pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AutomationPassLaneKey {
    TrackGain(TrackId),
    TrackMixer {
        track: TrackId,
        target: MixerLaneTarget,
    },
    NativeDevice {
        device: DeviceId,
        target: DeviceAutomationTarget,
    },
    Vst3Parameter {
        device: DeviceId,
        class: [u8; 16],
        parameter: u32,
    },
}

impl AutomationPassLaneKey {
    /// Resolve the console automation-mode owner (`Track`, `Return`, or `Main`)
    /// governing this lane in `project`.
    pub fn owner_in_project(self, project: &Project) -> Option<AutomationModeOwner> {
        match self {
            Self::TrackGain(track) | Self::TrackMixer { track, .. } => project
                .track(track)
                .map(|_| AutomationModeOwner::Track(track)),
            Self::NativeDevice { device, .. } | Self::Vst3Parameter { device, .. } => {
                let loc = project.device_location(device)?;
                match loc.owner {
                    DeviceOwner::Track(track) => Some(AutomationModeOwner::Track(track)),
                    DeviceOwner::Return(ret) => Some(AutomationModeOwner::Return(ret)),
                    DeviceOwner::Main => Some(AutomationModeOwner::Main),
                    DeviceOwner::Source(source) => project
                        .tracks()
                        .iter()
                        .find(|t| t.source_id() == Some(source))
                        .map(|t| AutomationModeOwner::Track(t.id()))
                        .or(Some(AutomationModeOwner::Main)),
                }
            }
        }
    }
}

/// Callback-verified playback clock stamp (never a wall clock).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AutomationPassClock {
    pub performance_frame: u64,
    pub content_frame: u64,
    pub loop_pass: u64,
}

impl AutomationPassClock {
    pub fn into_gain_take_end(self) -> GainTakeEnd {
        GainTakeEnd {
            performance_frame: self.performance_frame,
            content_frame: self.content_frame,
            loop_pass: self.loop_pass,
        }
    }
}

/// One callback-delivered event recorded on a lane in an active pass.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AutomationPassEvent {
    pub sequence: u64,
    pub clock: AutomationPassClock,
    pub value: f32,
}

/// One eligible control collected for initial Write-mode punch-in on playback start.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WritePunchInTarget {
    pub key: AutomationPassLaneKey,
    pub owner: AutomationModeOwner,
    pub initial_value: f32,
}

/// Provenance context attached to Gain touch/latch/write spans in a pass.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PassProvenance {
    pub project_generation: u64,
    pub canonical_revision: u64,
    pub audio_revision: u64,
    pub transport_epoch: u64,
    pub gesture_epoch: u64,
    pub sample_rate: u32,
}

/// Result of flushing an automation pass (either one owner or all active owners).
#[derive(Debug, Clone)]
pub struct AutomationPassCommit {
    /// Canonical automation commands to apply as one atomic Undo/Redo step.
    pub automation_commands: Vec<Command>,
    /// Optional post-pass `WriteEndBehavior` mode downgrade command
    /// (`Write -> Latch` or `Write -> Touch`) applied after the automation commit.
    pub mode_downgrade: Option<Command>,
}

impl AutomationPassCommit {
    pub fn is_empty(&self) -> bool {
        self.automation_commands.is_empty() && self.mode_downgrade.is_none()
    }
}

/// Outcome of committing an [`AutomationPassCommit`] through [`Session`].
#[derive(Debug)]
pub struct CommittedAutomationPass {
    pub commands_applied: usize,
    pub mode_downgraded: bool,
    pub prepared: Option<Arc<hex_engine::PreparedRevision>>,
}

#[derive(Clone, Debug)]
struct ActivePassLane {
    owner: AutomationModeOwner,
    mode: AutomationMode,
    latched: bool,
    gain_expected_epoch: u64,
    gesture_serial: u64,
    events: Vec<AutomationPassEvent>,
}

/// Control-side coordinator for concurrent Touch, Latch, and Write automation passes.
#[derive(Debug, Default)]
pub struct AutomationPassCoordinator {
    provenance: Option<PassProvenance>,
    lanes: BTreeMap<AutomationPassLaneKey, ActivePassLane>,
    next_serial: u64,
}

impl AutomationPassCoordinator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_active(&self) -> bool {
        !self.lanes.is_empty()
    }

    pub fn active_lane_count(&self) -> usize {
        self.lanes.len()
    }

    pub fn is_lane_latched(&self, key: AutomationPassLaneKey) -> bool {
        self.lanes.get(&key).is_some_and(|lane| lane.latched)
    }

    pub fn has_latched_lanes(&self) -> bool {
        self.lanes.values().any(|lane| lane.latched)
    }

    pub fn has_writing_lanes_for_owner(&self, owner: AutomationModeOwner) -> bool {
        self.lanes.values().any(|lane| lane.owner == owner)
    }

    pub fn active_lanes_for_owner(
        &self,
        owner: AutomationModeOwner,
    ) -> impl Iterator<Item = AutomationPassLaneKey> + '_ {
        self.lanes
            .iter()
            .filter(move |(_, lane)| lane.owner == owner)
            .map(|(key, _)| *key)
    }

    pub fn clear(&mut self) {
        self.lanes.clear();
        self.provenance = None;
    }

    /// Begin or update an automation pass lane according to its owner's console
    /// [`AutomationMode`] in `project`. Refuses `Off` and `Read` owners.
    pub fn begin_lane(
        &mut self,
        project: &Project,
        provenance: PassProvenance,
        key: AutomationPassLaneKey,
        initial: AutomationPassEvent,
    ) -> Result<AutomationMode, &'static str> {
        let owner = key
            .owner_in_project(project)
            .ok_or("automation target owner no longer exists")?;
        let mode = project
            .automation_mode(owner)
            .ok_or("automation target owner no longer exists")?;
        self.begin_lane_with_mode(project, provenance, key, initial, mode)
    }

    /// Start a lane using the transport selection without editing saved owner modes.
    pub fn begin_lane_with_mode(
        &mut self,
        project: &Project,
        provenance: PassProvenance,
        key: AutomationPassLaneKey,
        initial: AutomationPassEvent,
        mode: AutomationMode,
    ) -> Result<AutomationMode, &'static str> {
        let owner = key
            .owner_in_project(project)
            .ok_or("automation target owner no longer exists")?;
        if !mode.is_writing() {
            return Err("automation mode does not write");
        }
        if provenance.sample_rate != project.sample_rate() {
            return Err("automation pass sample rate changed");
        }
        if let Some(existing) = self.provenance
            && existing.transport_epoch != provenance.transport_epoch
        {
            return Err("automation pass transport epoch changed");
        }
        if let Some(lane) = self.lanes.get_mut(&key) {
            append_event(lane, initial)?;
            lane.latched = false;
            return Ok(lane.mode);
        }
        if self.lanes.len() >= MAX_CONCURRENT_PASS_LANES {
            return Err("concurrent automation pass lane limit reached");
        }
        validate_event(initial)?;
        let gain_expected_epoch = match key {
            AutomationPassLaneKey::TrackGain(track) => project
                .track(track)
                .ok_or("recorded track no longer exists")?
                .gain_lane()
                .recording_epoch(),
            _ => 0,
        };
        self.provenance.get_or_insert(provenance);
        self.next_serial = self.next_serial.saturating_add(1).max(1);
        let events = vec![initial];
        self.lanes.insert(
            key,
            ActivePassLane {
                owner,
                mode,
                latched: false,
                gain_expected_epoch,
                gesture_serial: self.next_serial,
                events,
            },
        );
        Ok(mode)
    }

    /// Append a callback-delivered event to an already active or latched lane.
    pub fn record_event(
        &mut self,
        key: AutomationPassLaneKey,
        event: AutomationPassEvent,
    ) -> Result<(), &'static str> {
        let lane = self
            .lanes
            .get_mut(&key)
            .ok_or("automation pass lane is not active")?;
        append_event(lane, event)?;
        lane.latched = false;
        Ok(())
    }

    /// Append a callback-delivered native device/host [`NativeParameterApplication`]
    /// normalized through [`NativeCaptureNormalization`].
    pub fn record_native_application(
        &mut self,
        project: &Project,
        provenance: PassProvenance,
        device: DeviceId,
        target: DeviceAutomationTarget,
        sequence: u64,
        application: NativeParameterApplication,
    ) -> Result<AutomationMode, &'static str> {
        let input_target = hex_engine::native_parameter_input_target(project, device, target)
            .map_err(|error| error.0)?;
        let capture =
            NativeParameterCapture::prepare(project, input_target).map_err(|error| error.0)?;
        let Some(value) = capture.value(application).map_err(|error| error.0)? else {
            return Err("native parameter clear is not a set event");
        };
        let key = AutomationPassLaneKey::NativeDevice { device, target };
        let event = AutomationPassEvent {
            sequence,
            clock: AutomationPassClock {
                performance_frame: application.performance_frame,
                content_frame: application.arrangement_frame,
                loop_pass: application.loop_pass,
            },
            value: value.get(),
        };
        if self.lanes.contains_key(&key) {
            self.record_event(key, event)?;
            let mode = self
                .lanes
                .get(&key)
                .map_or(AutomationMode::Read, |lane| lane.mode);
            Ok(mode)
        } else {
            self.begin_lane(project, provenance, key, event)
        }
    }

    /// Handle pointer release on `key`:
    /// - In **Touch** mode, seals `key` immediately at `end` and returns its
    ///   single-lane [`AutomationPassCommit`].
    /// - In **Latch** or **Write** mode, marks `key` as `latched = true`, keeps
    ///   holding it open for subsequent re-touches or pass flush, and returns `None`.
    pub fn release_lane(
        &mut self,
        project: &Project,
        key: AutomationPassLaneKey,
        end: AutomationPassClock,
    ) -> Result<Option<AutomationPassCommit>, &'static str> {
        let Some(mode) = self.lanes.get(&key).map(|lane| lane.mode) else {
            return Ok(None);
        };
        if mode.holds_after_release() {
            if let Some(lane) = self.lanes.get_mut(&key) {
                lane.latched = true;
            }
            return Ok(None);
        }
        self.seal_lanes(project, end, None, |candidate, _| candidate == key)
            .map(Some)
    }

    /// Build the complete batch before retiring any selected lane. A rejected
    /// clock or stale target must leave every recorded event available for retry.
    fn seal_lanes(
        &mut self,
        project: &Project,
        end: AutomationPassClock,
        mode_downgrade: Option<Command>,
        select: impl Fn(AutomationPassLaneKey, &ActivePassLane) -> bool,
    ) -> Result<AutomationPassCommit, &'static str> {
        let mut commands = Vec::new();
        let mut sealed = Vec::new();
        for (&key, lane) in &self.lanes {
            if !select(key, lane) {
                continue;
            }
            let provenance = self
                .provenance
                .ok_or("automation pass provenance is missing")?;
            if let Some(command) = build_lane_command(project, provenance, key, lane, end)? {
                commands.push(command);
            }
            sealed.push(key);
        }
        for key in sealed {
            self.lanes.remove(&key);
        }
        if self.lanes.is_empty() {
            self.provenance = None;
        }
        Ok(AutomationPassCommit {
            automation_commands: commands,
            mode_downgrade,
        })
    }

    /// Punch in all eligible/automated controls for every Track, Return, and Main
    /// currently in `AutomationMode::Write` at `start_clock`.
    pub fn begin_write_pass(
        &mut self,
        project: &Project,
        provenance: PassProvenance,
        start_clock: AutomationPassClock,
    ) -> Result<Vec<WritePunchInTarget>, &'static str> {
        let targets = collect_write_punch_in_targets(
            project,
            start_clock.content_frame,
            MAX_CONCURRENT_PASS_LANES.saturating_sub(self.lanes.len()),
        );
        let mut punched = Vec::with_capacity(targets.len());
        for target in targets {
            let event = AutomationPassEvent {
                sequence: 1,
                clock: start_clock,
                value: target.initial_value,
            };
            if self
                .begin_lane(project, provenance, target.key, event)
                .is_ok()
            {
                if let Some(lane) = self.lanes.get_mut(&target.key) {
                    lane.latched = true;
                }
                punched.push(target);
            }
        }
        Ok(punched)
    }

    /// Flush and seal ONLY the active/latched lanes owned by `owner` (for example,
    /// during a mid-playback `Latch -> Read` mode switch or `FlushOwnerAutomation`),
    /// leaving sibling owners' latched lanes running untouched.
    pub fn flush_owner(
        &mut self,
        project: &Project,
        owner: AutomationModeOwner,
        end: AutomationPassClock,
    ) -> Result<AutomationPassCommit, &'static str> {
        self.seal_lanes(project, end, None, |_, lane| lane.owner == owner)
    }

    /// Flush and seal ALL active/latched lanes across every owner at `end` (on
    /// Stop, Pause, Seek, or `FlushAutomationPass`), returning one atomic batch of
    /// automation commands plus any post-pass `WriteEndBehavior` mode downgrade.
    pub fn flush_all(
        &mut self,
        project: &Project,
        end: AutomationPassClock,
        write_end_behavior: WriteEndBehavior,
    ) -> Result<AutomationPassCommit, &'static str> {
        let downgrade = write_end_downgrade_command(project, write_end_behavior);
        self.seal_lanes(project, end, downgrade, |_, _| true)
    }

    /// Handle loop-pass completion for Write-mode owners: seals Write-mode lanes
    /// cleanly at `end` and applies `write_end_behavior` (default `Write -> Latch`)
    /// so subsequent loop passes do not destructively overwrite what was just written.
    pub fn on_loop_pass_completed(
        &mut self,
        project: &Project,
        end: AutomationPassClock,
        write_end_behavior: WriteEndBehavior,
    ) -> Result<AutomationPassCommit, &'static str> {
        let mode_downgrade = write_end_downgrade_command(project, write_end_behavior);
        if mode_downgrade.is_none() {
            return Ok(AutomationPassCommit {
                automation_commands: Vec::new(),
                mode_downgrade: None,
            });
        }
        // Unlike Stop, this operation also changes the owner's Write mode.
        // Reaching the old end linearly is not evidence that a pass completed.
        if end.loop_pass == 0
            || project
                .loop_region()
                .is_none_or(|region| region.start() != end.content_frame)
            || self.lanes.values().any(|lane| {
                lane.mode == AutomationMode::Write
                    && lane
                        .events
                        .first()
                        .is_some_and(|first| first.clock.loop_pass >= end.loop_pass)
            })
        {
            return Err("write pass did not finish at a recorded loop boundary");
        }
        self.seal_lanes(project, end, mode_downgrade, |_, lane| {
            lane.mode == AutomationMode::Write
        })
    }
}

/// Build the post-pass `AutomationCommand::SetAutomationModes` command for any
/// Track, Return, or Main currently in `AutomationMode::Write` according to
/// `behavior`. Returns `None` when `behavior == StayInWrite` or no owner is in `Write`.
pub fn write_end_downgrade_command(
    project: &Project,
    behavior: WriteEndBehavior,
) -> Option<Command> {
    let target_mode = match behavior {
        WriteEndBehavior::SwitchToLatch => AutomationMode::Latch,
        WriteEndBehavior::SwitchToTouch => AutomationMode::Touch,
        WriteEndBehavior::StayInWrite => return None,
    };
    let mut changes = Vec::new();
    if project.main_automation_mode() == AutomationMode::Write {
        changes.push((AutomationModeOwner::Main, target_mode));
    }
    for bus in project.return_tracks() {
        if bus.automation_mode() == AutomationMode::Write {
            changes.push((AutomationModeOwner::Return(bus.id()), target_mode));
        }
    }
    for track in project.tracks() {
        if track.automation_mode() == AutomationMode::Write {
            changes.push((AutomationModeOwner::Track(track.id()), target_mode));
        }
    }
    if changes.is_empty() {
        None
    } else {
        Some(Command::from(AutomationCommand::SetAutomationModes {
            changes,
        }))
    }
}

/// Collect eligible/automated controls on every Track, Return, and Main whose
/// console mode is `AutomationMode::Write` for initial Write-mode punch-in on
/// playback start. Bounded by `max_targets`.
pub fn collect_write_punch_in_targets(
    project: &Project,
    start_frame: u64,
    max_targets: usize,
) -> Vec<WritePunchInTarget> {
    if max_targets == 0 {
        return Vec::new();
    }
    let start_beat = project.tempo_map().frame_to_beat(start_frame).ok();
    let mut out = Vec::new();
    let mut push = |target: WritePunchInTarget| -> bool {
        if out.len() >= max_targets {
            return false;
        }
        out.push(target);
        true
    };

    // Tracks in Write mode: mixer Gain, Balance, Mute, active/automated Sends,
    // plus automated or host-level controls on track devices.
    for track in project.tracks() {
        if track.automation_mode() != AutomationMode::Write {
            continue;
        }
        let owner = AutomationModeOwner::Track(track.id());
        let gain_val = start_beat
            .and_then(|beat| track.gain_lane().touch_gain_at(beat))
            .unwrap_or_else(|| track.gain());
        if !push(WritePunchInTarget {
            key: AutomationPassLaneKey::TrackGain(track.id()),
            owner,
            initial_value: gain_val.clamp(0.0, 2.0),
        }) {
            return out;
        }
        let bal_val = start_beat
            .and_then(|beat| track.balance_lane().value_at(beat))
            .unwrap_or_else(|| track.balance());
        if !push(WritePunchInTarget {
            key: AutomationPassLaneKey::TrackMixer {
                track: track.id(),
                target: MixerLaneTarget::Balance,
            },
            owner,
            initial_value: bal_val.clamp(-1.0, 1.0),
        }) {
            return out;
        }
        let mute_val = start_beat
            .and_then(|beat| track.mute_lane().value_at(beat))
            .unwrap_or(if track.muted() { 1.0 } else { 0.0 });
        if !push(WritePunchInTarget {
            key: AutomationPassLaneKey::TrackMixer {
                track: track.id(),
                target: MixerLaneTarget::Mute,
            },
            owner,
            initial_value: if mute_val >= 0.5 { 1.0 } else { 0.0 },
        }) {
            return out;
        }
        let mut seen_returns: Vec<ReturnId> = Vec::new();
        for send in track.sends() {
            let ret = send.return_track();
            if seen_returns.contains(&ret) {
                continue;
            }
            seen_returns.push(ret);
            let val = start_beat
                .and_then(|beat| track.send_lane(ret).and_then(|l| l.value_at(beat)))
                .unwrap_or_else(|| send.gain());
            if !push(WritePunchInTarget {
                key: AutomationPassLaneKey::TrackMixer {
                    track: track.id(),
                    target: MixerLaneTarget::Send(ret),
                },
                owner,
                initial_value: val.clamp(0.0, 2.0),
            }) {
                return out;
            }
        }
        if !collect_device_write_targets(project, track.devices(), owner, start_beat, &mut push) {
            return out;
        }
    }

    // Returns in Write mode: automated or host controls on return devices.
    for bus in project.return_tracks() {
        if bus.automation_mode() != AutomationMode::Write {
            continue;
        }
        let owner = AutomationModeOwner::Return(bus.id());
        if !collect_device_write_targets(project, bus.devices(), owner, start_beat, &mut push) {
            return out;
        }
    }

    // Main in Write mode: automated or host controls on Main devices.
    if project.main_automation_mode() == AutomationMode::Write {
        let _ = collect_device_write_targets(
            project,
            project.main_devices(),
            AutomationModeOwner::Main,
            start_beat,
            &mut push,
        );
    }

    out
}

fn collect_device_write_targets(
    project: &Project,
    devices: &[hex_project::Device],
    owner: AutomationModeOwner,
    start_beat: Option<hex_project::BeatTime>,
    push: &mut impl FnMut(WritePunchInTarget) -> bool,
) -> bool {
    for device in devices {
        // Punch in every existing automated lane on this device (native or host).
        for lane in device.automation() {
            let target = lane.target;
            if matches!(target, DeviceAutomationTarget::Vst3 { .. }) {
                continue;
            }
            if hex_engine::native_parameter_input_target(project, device.id(), target).is_err() {
                continue;
            }
            let initial_value = start_beat
                .and_then(|beat| lane.value_at(beat))
                .map_or(0.5, AutomationValue::get);
            if !push(WritePunchInTarget {
                key: AutomationPassLaneKey::NativeDevice {
                    device: device.id(),
                    target,
                },
                owner,
                initial_value,
            }) {
                return false;
            }
        }
        // Always include HostBypass when the device has no explicit bypass lane yet
        // and supports native input.
        if device
            .automation_target(DeviceAutomationTarget::HostBypass)
            .is_none()
            && hex_engine::native_parameter_input_target(
                project,
                device.id(),
                DeviceAutomationTarget::HostBypass,
            )
            .is_ok()
            && !push(WritePunchInTarget {
                key: AutomationPassLaneKey::NativeDevice {
                    device: device.id(),
                    target: DeviceAutomationTarget::HostBypass,
                },
                owner,
                initial_value: if device.bypassed() { 1.0 } else { 0.0 },
            })
        {
            return false;
        }
    }
    true
}

fn validate_event(event: AutomationPassEvent) -> Result<(), &'static str> {
    if event.sequence == 0 || !event.value.is_finite() {
        return Err("automation pass event is invalid");
    }
    Ok(())
}

fn append_event(lane: &mut ActivePassLane, event: AutomationPassEvent) -> Result<(), &'static str> {
    validate_event(event)?;
    if let Some(prev) = lane.events.last()
        && (event.sequence <= prev.sequence
            || event.clock.performance_frame < prev.clock.performance_frame)
    {
        return Err("automation pass events are unordered");
    }
    if let Some(prev) = lane.events.last_mut()
        && prev.clock.performance_frame == event.clock.performance_frame
    {
        prev.sequence = event.sequence;
        prev.value = event.value;
        return Ok(());
    }
    if lane.events.len() >= MAX_EVENTS_PER_PASS_LANE {
        return Err("automation pass lane event capacity exceeded");
    }
    lane.events.push(event);
    Ok(())
}

fn build_lane_command(
    project: &Project,
    provenance: PassProvenance,
    key: AutomationPassLaneKey,
    lane: &ActivePassLane,
    end: AutomationPassClock,
) -> Result<Option<Command>, &'static str> {
    if lane.events.is_empty() {
        return Ok(None);
    }
    let first = lane.events[0];
    if end.performance_frame <= first.clock.performance_frame {
        return Err("automation pass ends before its first event is complete");
    }
    match key {
        AutomationPassLaneKey::TrackGain(track) => {
            let applied: Vec<AppliedGain> = lane
                .events
                .iter()
                .map(|event| AppliedGain {
                    sequence: event.sequence,
                    performance_frame: event.clock.performance_frame,
                    content_frame: event.clock.content_frame,
                    loop_pass: event.clock.loop_pass,
                    gain: event.value,
                })
                .collect();
            let next_epoch = lane
                .gain_expected_epoch
                .checked_add(1)
                .ok_or("recording epoch exhausted")?;
            let context = GainTouchContext {
                recording_epoch: next_epoch,
                project_generation: provenance.project_generation,
                canonical_revision: provenance.canonical_revision,
                audio_revision: provenance.audio_revision,
                transport_epoch: provenance.transport_epoch,
                gesture_epoch: provenance.gesture_epoch,
                gesture_serial: lane.gesture_serial,
                sample_rate: provenance.sample_rate,
                loop_pass: first.clock.loop_pass,
            };
            let spans = finish_take(
                project,
                track,
                lane.gain_expected_epoch,
                context,
                &applied,
                end.into_gain_take_end(),
            )?;
            if spans.is_empty() {
                Ok(None)
            } else {
                Ok(Some(Command::from(
                    AutomationCommand::SpliceGainTouchBatch {
                        track,
                        expected_epoch: lane.gain_expected_epoch,
                        spans,
                    },
                )))
            }
        }
        AutomationPassLaneKey::TrackMixer { track, target } => {
            let applied: Vec<AppliedGain> = lane
                .events
                .iter()
                .map(|event| AppliedGain {
                    sequence: event.sequence,
                    performance_frame: event.clock.performance_frame,
                    content_frame: event.clock.content_frame,
                    loop_pass: event.clock.loop_pass,
                    gain: event.value,
                })
                .collect();
            let points = finish_mixer_take(
                project,
                track,
                target,
                provenance.sample_rate,
                &applied,
                end.into_gain_take_end(),
            )?;
            Ok(Some(Command::from(
                AutomationCommand::SetTrackMixerAutomation {
                    track,
                    target,
                    points,
                },
            )))
        }
        AutomationPassLaneKey::NativeDevice { device, target } => {
            let spans = build_device_touch_spans(project, &lane.events, end)?;
            if spans.is_empty() {
                Ok(None)
            } else if matches!(target, DeviceAutomationTarget::Parameter(_))
                && let Some(owner) = project.device(device)
                && let lane = owner.automation_target(target)
                && lane.is_none_or(|l| l.touch.is_empty())
                && let Some(base) =
                    crate::capture_automation::continuous_base(project, device, target)?
            {
                let points = crate::capture_automation::recorded_curve(
                    project.tempo_map(),
                    lane.map_or(&[], |l| l.points.as_slice()),
                    base,
                    &spans,
                )?;
                Ok(Some(
                    AutomationCommand::ReplaceDeviceAutomationTarget {
                        device,
                        target,
                        points,
                    }
                    .into(),
                ))
            } else {
                Ok(Some(Command::from(
                    AutomationCommand::SpliceDeviceAutomationTouch {
                        device,
                        target,
                        vst3_class: None,
                        spans,
                    },
                )))
            }
        }
        AutomationPassLaneKey::Vst3Parameter {
            device,
            class,
            parameter,
        } => {
            let spans = build_device_touch_spans(project, &lane.events, end)?;
            if spans.is_empty() {
                Ok(None)
            } else {
                Ok(Some(Command::from(
                    AutomationCommand::SpliceDeviceAutomationTouch {
                        device,
                        target: DeviceAutomationTarget::Vst3 { parameter },
                        vst3_class: Some(class),
                        spans,
                    },
                )))
            }
        }
    }
}

/// A live controller pass normally publishes editable points. An existing
/// exact overlay must keep its untouched portions and underlying envelope.
pub enum Vst3EditorEdit {
    Curve(Vec<hex_project::AutomationPoint>),
    Overlay(Command),
}

/// Use the same loop and exclusive release rules as other transport passes.
pub fn vst3_editor_edit(
    project: &Project,
    device: DeviceId,
    parameter: u32,
    base: AutomationValue,
    discrete: bool,
    events: &[AutomationPassEvent],
    end: AutomationPassClock,
) -> Result<Vst3EditorEdit, &'static str> {
    vst3_editor_edits(project, device, parameter, base, discrete, [(events, end)])?
        .pop()
        .ok_or("empty vst3 automation take")
}

/// Project separate Touch gestures in performance order. Gaps retain the
/// original curve, and later visits in a loop replace only their own spans.
pub fn vst3_editor_edits<'a>(
    project: &Project,
    device: DeviceId,
    parameter: u32,
    base: AutomationValue,
    discrete: bool,
    intervals: impl IntoIterator<Item = (&'a [AutomationPassEvent], AutomationPassClock)>,
) -> Result<Vec<Vst3EditorEdit>, &'static str> {
    let target = DeviceAutomationTarget::Vst3 { parameter };
    let owner = project.device(device).ok_or("vst3 device changed")?;
    let vst3_class = owner
        .automation_target_class(target)
        .map_err(|error| error.0)?;
    let lane = owner.automation_target(target);
    let overlay = lane.is_some_and(|lane| !lane.touch.is_empty());
    let mut edits = Vec::new();
    let mut covered = Vec::new();
    let mut remaining = MAX_EVENTS_PER_PASS_LANE;
    let mut previous_end = None;
    for (events, end) in intervals {
        if events.is_empty()
            || events.len() > remaining
            || previous_end.is_some_and(|last| last > events[0].clock.performance_frame)
            || events
                .windows(2)
                .any(|pair| pair[0].clock.performance_frame >= pair[1].clock.performance_frame)
        {
            return Err("invalid vst3 editor recording interval");
        }
        remaining -= events.len();
        previous_end = Some(end.performance_frame);
        let spans = build_device_touch_spans(project, events, end)?;
        if overlay {
            // A splice has to be disjoint in arrangement time. Different
            // loop passes therefore remain distinct commands in one batch.
            edits.push(Vst3EditorEdit::Overlay(
                AutomationCommand::SpliceDeviceAutomationTouch {
                    device,
                    target,
                    vst3_class,
                    spans,
                }
                .into(),
            ));
        } else {
            covered.extend(spans);
        }
    }
    if previous_end.is_none() {
        return Err("empty vst3 automation take");
    }
    if !overlay {
        let points = crate::capture_automation::recorded_points(
            project.tempo_map(),
            lane.map_or(&[], |lane| &lane.points),
            base,
            &covered,
            discrete,
        )?;
        edits.push(Vst3EditorEdit::Curve(points));
    }
    Ok(edits)
}

pub(crate) fn build_device_touch_spans(
    project: &Project,
    events: &[AutomationPassEvent],
    end: AutomationPassClock,
) -> Result<Vec<DeviceAutomationTouchSpan>, &'static str> {
    if events.is_empty() {
        return Ok(Vec::new());
    }
    let first = events[0];
    let passes = crate::recorded_passes::RecordedPasses::new(
        first.clock.content_frame,
        first.clock.loop_pass,
        end.loop_pass,
        project.loop_region(),
    )?;

    for event in events {
        if event.clock.performance_frame < first.clock.performance_frame
            || event.clock.performance_frame >= end.performance_frame
        {
            return Err("device take events are outside the take interval");
        }
        if passes.position(event.clock.performance_frame - first.clock.performance_frame)?
            != (event.clock.content_frame, event.clock.loop_pass)
        {
            return Err("device take transport history is discontinuous");
        }
        let _ = AutomationValue::new(event.value).map_err(|error| error.0)?;
    }
    if passes.position(end.performance_frame - first.clock.performance_frame)?
        != (end.content_frame, end.loop_pass)
    {
        return Err("device take release history is discontinuous");
    }

    let duration = end.performance_frame - first.clock.performance_frame;
    let pieces = passes.pieces(end.content_frame)?;
    if pieces > MAX_DEVICE_AUTOMATION_TOUCH_SPANS {
        return Err("device take exceeds bounded loop span capacity");
    }

    let exact_beat = |frame: u64| -> Result<hex_project::BeatTime, &'static str> {
        let beat = project
            .tempo_map()
            .frame_to_beat(frame)
            .map_err(|error| error.0)?;
        if project
            .tempo_map()
            .beat_to_frame(beat)
            .map_err(|error| error.0)?
            != frame
        {
            return Err("device take sample position cannot be represented exactly");
        }
        Ok(beat)
    };

    let mut spans = Vec::with_capacity(pieces);
    let mut total_steps = 0usize;
    let mut cursor = first.clock.performance_frame;
    let mut event_index = 0usize;
    let mut held = AutomationValue::new(first.value).map_err(|error| error.0)?;

    // Keep the lead-in before the loop and the last visit to each loop frame.
    // Consume skipped events below so their held value carries into the tail.
    let overwritten = passes.wrapped_region().and_then(|region| {
        let lead = region.start().saturating_sub(first.clock.content_frame);
        let keep = region.end().max(end.content_frame) - region.start();
        let skip_to = duration.saturating_sub(keep);
        (lead < skip_to).then(|| (cursor + lead)..(cursor + skip_to))
    });
    while cursor < end.performance_frame {
        if let Some(skip) = &overwritten
            && cursor == skip.start
        {
            cursor = skip.end;
        }
        let (start_frame, pass) = passes.position(cursor - first.clock.performance_frame)?;
        let limit = overwritten
            .as_ref()
            .filter(|skip| cursor < skip.start)
            .map_or(end.performance_frame, |skip| skip.start);
        let until = passes.span_length(start_frame, pass, limit - cursor);
        let finish = cursor
            .checked_add(until)
            .ok_or("device take frame overflow")?;
        let end_frame = start_frame
            .checked_add(until)
            .ok_or("device take frame overflow")?;
        while event_index < events.len() && events[event_index].clock.performance_frame <= cursor {
            held = AutomationValue::new(events[event_index].value).map_err(|error| error.0)?;
            event_index += 1;
        }
        let start = exact_beat(start_frame)?;
        let end_beat = exact_beat(end_frame)?;
        let remaining =
            events[event_index..].partition_point(|event| event.clock.performance_frame < finish);
        let mut steps = Vec::with_capacity(remaining + 1);
        steps.push(DeviceAutomationTouchStep {
            beat: start,
            value: held,
        });
        for event in &events[event_index..event_index + remaining] {
            let beat = exact_beat(start_frame + (event.clock.performance_frame - cursor))?;
            let value = AutomationValue::new(event.value).map_err(|error| error.0)?;
            if let Some(last) = steps.last_mut()
                && last.beat == beat
            {
                last.value = value;
            } else {
                steps.push(DeviceAutomationTouchStep { beat, value });
            }
            held = value;
        }
        event_index += remaining;
        total_steps = total_steps
            .checked_add(steps.len())
            .ok_or("device take step count overflow")?;
        if total_steps > MAX_DEVICE_AUTOMATION_TOUCH_STEPS_PER_LANE {
            return Err("device take exceeds bounded step capacity");
        }
        spans.push(DeviceAutomationTouchSpan {
            start,
            end: end_beat,
            steps,
        });
        cursor = finish;
    }

    spans.sort_unstable_by_key(|span| span.start);
    Ok(spans)
}

impl Session {
    /// Atomically commit a flushed multi-lane Touch, Latch, or Write automation
    /// pass as one Undo/Redo step (`Editor::execute_many_prepared`) with
    /// prepare-before-commit, then apply any post-pass `WriteEndBehavior` mode
    /// downgrade cleanly.
    pub fn commit_automation_pass(
        &mut self,
        pass: AutomationPassCommit,
        previous: Option<&hex_engine::PreparedRevision>,
    ) -> Result<CommittedAutomationPass, SessionError> {
        let mut prepared = None;
        let commands_applied = pass.automation_commands.len();
        if !pass.automation_commands.is_empty() {
            let media = self.media_bank();
            let sine_table = self.sine_table();
            let (_, next_prepared) = self.editor.execute_many_prepared(
                pass.automation_commands,
                |candidate, _results| {
                    prepare_with_waveforms(
                        candidate,
                        &media,
                        Arc::clone(&sine_table),
                        previous.map(|rev| rev.session().as_ref()),
                        &self.audio_transforms,
                        &self.audio_clip_waveforms,
                    )
                    .map(Arc::new)
                    .map_err(SessionError::from)
                },
            )?;
            prepared = Some(next_prepared);
        }
        let mut mode_downgraded = false;
        if let Some(mode_cmd) = pass.mode_downgrade {
            let media = self.media_bank();
            let sine_table = self.sine_table();
            let prev_session = prepared
                .as_deref()
                .or(previous)
                .map(|rev| rev.session().as_ref());
            let (_, next_prepared) =
                self.editor
                    .execute_many_prepared(vec![mode_cmd], |candidate, _results| {
                        prepare_with_waveforms(
                            candidate,
                            &media,
                            Arc::clone(&sine_table),
                            prev_session,
                            &self.audio_transforms,
                            &self.audio_clip_waveforms,
                        )
                        .map(Arc::new)
                        .map_err(SessionError::from)
                    })?;
            prepared = Some(next_prepared);
            mode_downgraded = true;
        }
        Ok(CommittedAutomationPass {
            commands_applied,
            mode_downgraded,
            prepared,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_devices::utility::{UTILITY_DEFINITION, parameter};
    use hex_engine::{
        NativeTransientOperation, NativeTransientValue, ProcessorChainOwner,
        ProcessorInstanceIdentity,
    };
    use hex_lattice_contract::{HostGain, NativeDeviceMetadata, ParameterValue};
    use hex_project::{AutomationInterpolation, Created, DeviceCommand, TrackCommand};

    fn test_provenance(sample_rate: u32) -> PassProvenance {
        PassProvenance {
            project_generation: 1,
            canonical_revision: 1,
            audio_revision: 1,
            transport_epoch: 1,
            gesture_epoch: 1,
            sample_rate,
        }
    }

    fn clock(frame: u64, loop_pass: u64) -> AutomationPassClock {
        AutomationPassClock {
            performance_frame: frame,
            content_frame: frame,
            loop_pass,
        }
    }

    fn setup_session() -> (
        Session,
        TrackId,
        TrackId,
        ReturnId,
        DeviceId,
        DeviceId,
        DeviceId,
    ) {
        let mut session = Session::new(48_000, 32, 48_000 * 60).unwrap();
        let Created::Track(track1) = session
            .editor
            .execute(Command::from(TrackCommand::AddTrack {
                name: "track one".into(),
            }))
            .unwrap()
        else {
            panic!("track1");
        };
        let Created::Track(track2) = session
            .editor
            .execute(Command::from(TrackCommand::AddTrack {
                name: "track two".into(),
            }))
            .unwrap()
        else {
            panic!("track2");
        };
        let Created::ReturnTrack(ret) = session
            .editor
            .execute(Command::from(TrackCommand::AddReturnTrack {
                name: "return a".into(),
            }))
            .unwrap()
        else {
            panic!("return");
        };
        let Created::Device(dev_t1) = session
            .editor
            .execute(Command::from(DeviceCommand::InsertDevice {
                track: track1,
                before: None,
                state: UTILITY_DEFINITION.default_state().unwrap(),
            }))
            .unwrap()
        else {
            panic!("dev_t1");
        };
        let Created::Device(dev_ret) = session
            .editor
            .execute(Command::from(DeviceCommand::InsertReturnDevice {
                return_track: ret,
                before: None,
                state: UTILITY_DEFINITION.default_state().unwrap(),
            }))
            .unwrap()
        else {
            panic!("dev_ret");
        };
        let Created::Device(dev_main) = session
            .editor
            .execute(Command::from(DeviceCommand::InsertMainDevice {
                before: None,
                state: UTILITY_DEFINITION.default_state().unwrap(),
            }))
            .unwrap()
        else {
            panic!("dev_main");
        };
        (session, track1, track2, ret, dev_t1, dev_ret, dev_main)
    }

    #[test]
    fn looped_device_touch_keeps_the_lead_in_and_latest_visit_to_each_frame() {
        let (mut session, _, _, _, _, _, device) = setup_session();
        session
            .editor
            .execute(Command::from(TrackCommand::SetLoopRegion {
                start: 256,
                end: 768,
                enabled: true,
            }))
            .unwrap();
        let original = session.project().snapshot();
        let key = AutomationPassLaneKey::NativeDevice {
            device,
            target: DeviceAutomationTarget::HostBypass,
        };
        let mut pass = AutomationPassCoordinator::new();
        let event = |sequence, content_frame, loop_pass, value| AutomationPassEvent {
            sequence,
            clock: AutomationPassClock {
                performance_frame: content_frame + 512 * loop_pass,
                content_frame,
                loop_pass,
            },
            value,
        };
        pass.begin_lane_with_mode(
            session.project(),
            test_provenance(48_000),
            key,
            event(1, 128, 0, 1.0),
            AutomationMode::Latch,
        )
        .unwrap();
        pass.record_event(key, event(2, 256, 1, 0.0)).unwrap();
        pass.record_event(key, event(3, 512, 1, 1.0)).unwrap();
        pass.record_event(key, event(4, 320, 2, 0.0)).unwrap();
        let take = pass
            .flush_all(
                session.project(),
                event(5, 384, 2, 0.0).clock,
                WriteEndBehavior::StayInWrite,
            )
            .unwrap();
        session.commit_automation_pass(take, None).unwrap();
        let project = session.project();
        let lane = project.main_devices()[0]
            .automation_target(DeviceAutomationTarget::HostBypass)
            .unwrap();
        for (frame, expected) in [
            (128, 1.0),
            (255, 1.0),
            (256, 1.0),
            (319, 1.0),
            (320, 0.0),
            (383, 0.0),
            (384, 0.0),
            (511, 0.0),
            (512, 1.0),
            (767, 1.0),
        ] {
            let beat = project.tempo_map().frame_to_beat(frame).unwrap();
            assert_eq!(
                lane.value_at(beat).map(|v| v.get()),
                Some(expected),
                "frame {frame}"
            );
        }
        assert!(session.editor.undo());
        assert_eq!(session.project().snapshot(), original);
    }

    #[test]
    fn device_latch_continues_after_loop_is_disabled() {
        let (mut session, _, _, _, _, _, device) = setup_session();
        session
            .editor
            .execute(Command::from(TrackCommand::SetLoopRegion {
                start: 256,
                end: 768,
                enabled: false,
            }))
            .unwrap();
        let original = session.project().snapshot();
        let key = AutomationPassLaneKey::NativeDevice {
            device,
            target: DeviceAutomationTarget::HostBypass,
        };
        let mut pass = AutomationPassCoordinator::new();
        let event = |sequence, content_frame, loop_pass, value| AutomationPassEvent {
            sequence,
            clock: AutomationPassClock {
                performance_frame: content_frame + 512 * loop_pass,
                content_frame,
                loop_pass,
            },
            value,
        };
        pass.begin_lane_with_mode(
            session.project(),
            test_provenance(48_000),
            key,
            event(1, 128, 0, 1.0),
            AutomationMode::Latch,
        )
        .unwrap();
        pass.record_event(key, event(2, 512, 1, 0.0)).unwrap();
        pass.record_event(key, event(3, 832, 2, 1.0)).unwrap();
        let take = pass
            .flush_all(
                session.project(),
                event(4, 960, 2, 1.0).clock,
                WriteEndBehavior::StayInWrite,
            )
            .unwrap();
        session.commit_automation_pass(take, None).unwrap();
        let project = session.project();
        let lane = project.main_devices()[0]
            .automation_target(DeviceAutomationTarget::HostBypass)
            .unwrap();
        for (frame, expected) in [
            (128, 1.0),
            (255, 1.0),
            (256, 0.0),
            (767, 0.0),
            (768, 0.0),
            (831, 0.0),
            (832, 1.0),
            (959, 1.0),
        ] {
            let beat = project.tempo_map().frame_to_beat(frame).unwrap();
            assert_eq!(
                lane.value_at(beat).map(|v| v.get()),
                Some(expected),
                "frame {frame}"
            );
        }
        assert!(session.editor.undo());
        assert_eq!(session.project().snapshot(), original);
    }

    #[test]
    fn global_latch_prepares_all_owners_and_holds_a_read_lane_without_changing_modes() {
        let (session, track, _, _, effect, send, main) = setup_session();
        let project = session.project();
        let targets = hex_engine::global_native_parameter_targets(project).unwrap();
        for device in [effect, send, main] {
            assert!(targets.iter().any(|target| target.device() == device));
        }
        let mut pass = AutomationPassCoordinator::new();
        let key = AutomationPassLaneKey::TrackMixer {
            track,
            target: MixerLaneTarget::Mute,
        };
        pass.begin_lane_with_mode(
            project,
            test_provenance(48_000),
            key,
            AutomationPassEvent {
                sequence: 1,
                clock: clock(100, 0),
                value: 1.0,
            },
            AutomationMode::Latch,
        )
        .unwrap();
        assert!(
            pass.release_lane(project, key, clock(101, 0))
                .unwrap()
                .is_none()
        );
        assert!(pass.is_lane_latched(key));
        let stale = AutomationPassEvent {
            sequence: 1,
            clock: clock(102, 0),
            value: 0.0,
        };
        assert!(
            pass.begin_lane_with_mode(
                project,
                test_provenance(48_000),
                key,
                stale,
                AutomationMode::Latch
            )
            .is_err()
        );
        assert!(pass.is_lane_latched(key));
        assert!(pass.record_event(key, stale).is_err());
        assert!(pass.is_lane_latched(key));
        let commit = pass
            .flush_all(project, clock(500, 0), WriteEndBehavior::StayInWrite)
            .unwrap();
        assert_eq!(commit.automation_commands.len(), 1);
        assert!(commit.mode_downgrade.is_none());
        assert!(!project.has_writing_automation_modes());
    }

    #[test]
    fn invalid_first_events_leave_the_automation_pass_available() {
        let (session, track, ..) = setup_session();
        let project = session.project();
        let mut pass = AutomationPassCoordinator::new();
        let mut provenance = test_provenance(48_000);
        let begin = |pass: &mut AutomationPassCoordinator, provenance, target, sequence, value| {
            pass.begin_lane_with_mode(
                project,
                provenance,
                AutomationPassLaneKey::TrackMixer { track, target },
                AutomationPassEvent {
                    sequence,
                    clock: clock(100, 0),
                    value,
                },
                AutomationMode::Latch,
            )
        };
        assert!(begin(&mut pass, provenance, MixerLaneTarget::Mute, 0, 1.0).is_err());
        assert!(!pass.is_active());
        provenance.transport_epoch += 1;
        begin(&mut pass, provenance, MixerLaneTarget::Mute, 1, 1.0).unwrap();
        for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert!(begin(&mut pass, provenance, MixerLaneTarget::Balance, 1, value).is_err());
            assert_eq!(pass.active_lane_count(), 1);
        }
        begin(&mut pass, provenance, MixerLaneTarget::Balance, 1, 0.25).unwrap();
        let commit = pass
            .flush_all(project, clock(200, 0), WriteEndBehavior::StayInWrite)
            .unwrap();
        assert_eq!(commit.automation_commands.len(), 2);
    }

    #[test]
    fn stale_stop_preserves_earlier_and_later_lanes_for_one_retry() {
        let (session, track, ..) = setup_session();
        let project = session.project();
        let mut pass = AutomationPassCoordinator::new();
        for (frame, target) in [
            (100, MixerLaneTarget::Balance),
            (200, MixerLaneTarget::Mute),
        ] {
            pass.begin_lane_with_mode(
                project,
                test_provenance(48_000),
                AutomationPassLaneKey::TrackMixer { track, target },
                AutomationPassEvent {
                    sequence: 1,
                    clock: clock(frame, 0),
                    value: 1.0,
                },
                AutomationMode::Latch,
            )
            .unwrap();
        }
        for end in [199, 200] {
            assert!(
                pass.flush_all(project, clock(end, 0), WriteEndBehavior::StayInWrite)
                    .is_err()
            );
            assert_eq!(pass.active_lane_count(), 2);
        }
        let commit = pass
            .flush_all(project, clock(201, 0), WriteEndBehavior::StayInWrite)
            .unwrap();
        assert_eq!(commit.automation_commands.len(), 2);
        assert!(!pass.is_active());
    }

    #[test]
    fn multi_lane_latch_pass_commits_gain_balance_mute_send_native_host_in_one_atomic_undo_step() {
        let (mut session, track1, track2, ret, dev_t1, dev_ret, dev_main) = setup_session();
        session
            .editor
            .execute(Command::from(AutomationCommand::SetAutomationModes {
                changes: vec![
                    (AutomationModeOwner::Track(track1), AutomationMode::Latch),
                    (AutomationModeOwner::Track(track2), AutomationMode::Touch),
                    (AutomationModeOwner::Return(ret), AutomationMode::Latch),
                    (AutomationModeOwner::Main, AutomationMode::Latch),
                ],
            }))
            .unwrap();

        // Owner-aware external target preparation automatically includes writing Track, Return, and Main!
        let auto_targets =
            hex_engine::armed_track_native_parameter_targets(session.project(), &[]).unwrap();
        assert!(auto_targets.iter().any(|t| t.device() == dev_t1));
        assert!(auto_targets.iter().any(|t| t.device() == dev_ret));
        assert!(auto_targets.iter().any(|t| t.device() == dev_main));

        let mut pass = AutomationPassCoordinator::new();
        let prov = test_provenance(48_000);

        // Touch Track 2 Gain -> releases immediately on pointer up.
        let t2_gain = AutomationPassLaneKey::TrackGain(track2);
        pass.begin_lane(
            session.project(),
            prov,
            t2_gain,
            AutomationPassEvent {
                sequence: 1,
                clock: clock(0, 0),
                value: 0.75,
            },
        )
        .unwrap();
        assert!(
            pass.release_lane(session.project(), t2_gain, clock(24_000, 1))
                .is_err()
        );
        let touch_commit = pass
            .release_lane(session.project(), t2_gain, clock(24_000, 0))
            .unwrap()
            .expect("Touch release commits immediately");
        assert_eq!(touch_commit.automation_commands.len(), 1);
        session.commit_automation_pass(touch_commit, None).unwrap();

        // Latch concurrently on Track 1 (Gain, Balance, Mute, Send, Utility Gain, HostInputGain, HostBypass),
        // Return (HostOutputGain), and Main (Utility Gain).
        let t1_gain = AutomationPassLaneKey::TrackGain(track1);
        let t1_bal = AutomationPassLaneKey::TrackMixer {
            track: track1,
            target: MixerLaneTarget::Balance,
        };
        let t1_mute = AutomationPassLaneKey::TrackMixer {
            track: track1,
            target: MixerLaneTarget::Mute,
        };
        let t1_send = AutomationPassLaneKey::TrackMixer {
            track: track1,
            target: MixerLaneTarget::Send(ret),
        };
        for (key, value) in [
            (t1_gain, 0.5),
            (t1_bal, -0.5),
            (t1_mute, 1.0),
            (t1_send, 0.8),
        ] {
            pass.begin_lane(
                session.project(),
                prov,
                key,
                AutomationPassEvent {
                    sequence: 1,
                    clock: clock(24_000, 0),
                    value,
                },
            )
            .unwrap();
            assert!(
                pass.release_lane(session.project(), key, clock(36_000, 0))
                    .unwrap()
                    .is_none(),
                "Latch release must hold without committing early"
            );
            assert!(pass.is_lane_latched(key));
        }

        // Record native device provider param, HostInputGain, HostOutputGain, and HostBypass via NativeParameterApplication.
        pass.record_native_application(
            session.project(),
            prov,
            dev_t1,
            DeviceAutomationTarget::Parameter(parameter::GAIN),
            1,
            NativeParameterApplication {
                identity: ProcessorInstanceIdentity::new(
                    ProcessorChainOwner::Track(track1.value()),
                    dev_t1.value(),
                )
                .unwrap(),
                operation: NativeTransientOperation::Set(NativeTransientValue::Parameter {
                    id: parameter::GAIN,
                    value: ParameterValue::Float(0.5),
                }),
                arrangement_frame: 24_000,
                loop_pass: 0,
                performance_frame: 24_000,
                remaining_latency_frames: 0,
            },
        )
        .unwrap();
        pass.record_native_application(
            session.project(),
            prov,
            dev_t1,
            DeviceAutomationTarget::HostBypass,
            1,
            NativeParameterApplication {
                identity: ProcessorInstanceIdentity::new(
                    ProcessorChainOwner::Track(track1.value()),
                    dev_t1.value(),
                )
                .unwrap(),
                operation: NativeTransientOperation::Set(NativeTransientValue::HostBypass(true)),
                arrangement_frame: 24_000,
                loop_pass: 0,
                performance_frame: 24_000,
                remaining_latency_frames: 0,
            },
        )
        .unwrap();
        pass.record_native_application(
            session.project(),
            prov,
            dev_ret,
            DeviceAutomationTarget::HostOutputGain,
            1,
            NativeParameterApplication {
                identity: ProcessorInstanceIdentity::new(
                    ProcessorChainOwner::Return(ret.value()),
                    dev_ret.value(),
                )
                .unwrap(),
                operation: NativeTransientOperation::Set(NativeTransientValue::HostOutputGain(
                    HostGain::from_normalized(0.75).unwrap(),
                )),
                arrangement_frame: 24_000,
                loop_pass: 0,
                performance_frame: 24_000,
                remaining_latency_frames: 0,
            },
        )
        .unwrap();
        pass.record_native_application(
            session.project(),
            prov,
            dev_main,
            DeviceAutomationTarget::HostInputGain,
            1,
            NativeParameterApplication {
                identity: ProcessorInstanceIdentity::new(
                    ProcessorChainOwner::Main,
                    dev_main.value(),
                )
                .unwrap(),
                operation: NativeTransientOperation::Set(NativeTransientValue::HostInputGain(
                    HostGain::from_normalized(0.25).unwrap(),
                )),
                arrangement_frame: 24_000,
                loop_pass: 0,
                performance_frame: 24_000,
                remaining_latency_frames: 0,
            },
        )
        .unwrap();

        assert_eq!(pass.active_lane_count(), 8);

        // Mid-playback mode switch flush on Return only: leaves Track 1 and Main latched!
        assert!(
            pass.flush_owner(
                session.project(),
                AutomationModeOwner::Return(ret),
                clock(48_000, 1)
            )
            .is_err()
        );
        assert_eq!(pass.active_lane_count(), 8);
        let ret_flush = pass
            .flush_owner(
                session.project(),
                AutomationModeOwner::Return(ret),
                clock(48_000, 0),
            )
            .unwrap();
        assert_eq!(ret_flush.automation_commands.len(), 1);
        assert_eq!(pass.active_lane_count(), 7);
        session.commit_automation_pass(ret_flush, None).unwrap();

        // End-of-pass flush_all commits all 7 remaining lanes in ONE atomic Batch Undo step!
        assert!(
            pass.flush_all(
                session.project(),
                clock(72_000, 1),
                WriteEndBehavior::StayInWrite
            )
            .is_err()
        );
        assert_eq!(pass.active_lane_count(), 7);
        let all_flush = pass
            .flush_all(
                session.project(),
                clock(72_000, 0),
                WriteEndBehavior::SwitchToLatch,
            )
            .unwrap();
        assert_eq!(all_flush.automation_commands.len(), 7);
        assert!(all_flush.mode_downgrade.is_none());
        let committed = session.commit_automation_pass(all_flush, None).unwrap();
        assert_eq!(committed.commands_applied, 7);

        // Verify all lanes wrote into canonical project state, including stepped Mute and HostBypass.
        let t1 = session.project().track(track1).unwrap();
        assert!(!t1.gain_lane().spans().is_empty());
        let held = session.project().tempo_map().frame_to_beat(60_000).unwrap();
        assert_eq!(t1.balance_lane().value_at(held), Some(-0.5));
        assert!(!t1.mute_lane().is_empty());
        assert!(
            t1.mute_lane()
                .points()
                .iter()
                .all(|p| p.outgoing == AutomationInterpolation::Step)
        );
        assert_eq!(t1.send_lane(ret).unwrap().value_at(held), Some(0.8));
        assert!(
            t1.devices()[0]
                .automation_target(DeviceAutomationTarget::Parameter(parameter::GAIN))
                .is_some()
        );
        assert!(
            t1.devices()[0]
                .automation_target(DeviceAutomationTarget::HostBypass)
                .is_some()
        );
        assert!(
            session.project().main_devices()[0]
                .automation_target(DeviceAutomationTarget::HostInputGain)
                .is_some()
        );

        let recorded = session.project().snapshot();
        assert!(session.editor.undo());
        let t1_after_undo = session.project().track(track1).unwrap();
        assert!(t1_after_undo.gain_lane().spans().is_empty());
        assert!(t1_after_undo.balance_lane().is_empty());
        assert!(t1_after_undo.mute_lane().is_empty());
        assert!(t1_after_undo.send_lane(ret).is_none());
        assert!(
            t1_after_undo.devices()[0]
                .automation_target(DeviceAutomationTarget::HostBypass)
                .is_none()
        );
        assert!(
            session.project().main_devices()[0]
                .automation_target(DeviceAutomationTarget::HostInputGain)
                .is_none()
        );
        assert!(session.editor.redo());
        assert_eq!(session.project().snapshot(), recorded);
    }

    #[test]
    fn write_mode_punches_in_on_play_overwrites_loop_wraps_and_auto_drops_per_preference() {
        let (mut session, track1, _track2, _ret, _dev_t1, _dev_ret, _dev_main) = setup_session();
        session
            .editor
            .execute(Command::from(TrackCommand::SetLoopRegion {
                start: 0,
                end: 48_000,
                enabled: true,
            }))
            .unwrap();
        session
            .editor
            .execute(Command::from(AutomationCommand::SetAutomationMode {
                owner: AutomationModeOwner::Track(track1),
                mode: AutomationMode::Write,
            }))
            .unwrap();

        let mut pass = AutomationPassCoordinator::new();
        let prov = test_provenance(48_000);
        let punched = pass
            .begin_write_pass(session.project(), prov, clock(0, 0))
            .unwrap();
        assert!(
            punched
                .iter()
                .any(|t| t.key == AutomationPassLaneKey::TrackGain(track1))
        );
        assert!(punched.iter().any(|t| {
            t.key
                == AutomationPassLaneKey::TrackMixer {
                    track: track1,
                    target: MixerLaneTarget::Mute,
                }
        }));

        // User moves Gain mid-pass across a loop boundary.
        pass.record_event(
            AutomationPassLaneKey::TrackGain(track1),
            AutomationPassEvent {
                sequence: 2,
                clock: AutomationPassClock {
                    performance_frame: 24_000,
                    content_frame: 24_000,
                    loop_pass: 0,
                },
                value: 0.4,
            },
        )
        .unwrap();

        // Loop pass finishes at frame 48_000 (content wraps to 0 on pass 1): default SwitchToLatch!
        let loop_end = AutomationPassClock {
            performance_frame: 48_000,
            content_frame: 0,
            loop_pass: 1,
        };
        assert!(
            pass.on_loop_pass_completed(
                session.project(),
                clock(48_000, 0),
                WriteEndBehavior::SwitchToLatch
            )
            .is_err()
        );
        assert_eq!(pass.active_lane_count(), punched.len());
        let commit = pass
            .on_loop_pass_completed(session.project(), loop_end, WriteEndBehavior::SwitchToLatch)
            .unwrap();
        assert!(!commit.automation_commands.is_empty());
        assert!(commit.mode_downgrade.is_some());
        let outcome = session.commit_automation_pass(commit, None).unwrap();
        assert!(outcome.mode_downgraded);
        assert_eq!(
            session
                .project()
                .automation_mode(AutomationModeOwner::Track(track1)),
            Some(AutomationMode::Latch)
        );

        // Verify SwitchToTouch and StayInWrite behaviors as well.
        session
            .editor
            .execute(Command::from(AutomationCommand::SetAutomationMode {
                owner: AutomationModeOwner::Track(track1),
                mode: AutomationMode::Write,
            }))
            .unwrap();
        assert!(
            write_end_downgrade_command(session.project(), WriteEndBehavior::StayInWrite).is_none()
        );
        let to_touch =
            write_end_downgrade_command(session.project(), WriteEndBehavior::SwitchToTouch)
                .unwrap();
        session.editor.execute(to_touch).unwrap();
        assert_eq!(
            session
                .project()
                .automation_mode(AutomationModeOwner::Track(track1)),
            Some(AutomationMode::Touch)
        );
    }
}
