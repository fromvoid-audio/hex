//! Original-editor moves arrive after successful SDK processing. Keep them
//! separate from the disposable last-touch guide and the explicitly armed
//! draft writer. Session projects the pass, then the ordinary lane receipt
//! owns the preview until canonical publication.
use super::lanes::EditorSubmission;
use super::*;
use hex_editor_backend::PluginEditorInput;
use hex_session::automation_pass::{
    AutomationPassClock, AutomationPassCommit, AutomationPassEvent, MAX_CONCURRENT_PASS_LANES,
    MAX_EVENTS_PER_PASS_LANE, Vst3EditorEdit, vst3_editor_edits,
};

pub(super) struct EditorTake {
    pub(super) target: Target,
    pub(super) revision: u64,
    binding: hex_lattice_contract::ForeignProcessorBinding,
    transport_epoch: Option<u64>,
    base: AutomationValue,
    discrete: bool,
    latch: bool,
    preview_only: bool,
    events: Vec<AutomationPassEvent>,
    release: Option<AutomationPassClock>,
    breaks: Vec<(usize, AutomationPassClock)>,
}

impl EditorTake {
    fn record(&mut self, input: &PluginEditorInput, join_within: u64) -> Result<(), &'static str> {
        if let Some(value) = input.value {
            let event = AutomationPassEvent {
                sequence: input.sequence,
                clock: input.clock,
                value: value.normalized() as f32,
            };
            if let Some(last) = self.events.last() {
                if last.sequence >= event.sequence
                    || last.clock.performance_frame > event.clock.performance_frame
                {
                    return Err("vst3 automation source changed");
                }
                if last.clock.performance_frame == event.clock.performance_frame {
                    self.events.pop();
                } else if self.events.len() >= MAX_EVENTS_PER_PASS_LANE {
                    return Err("vst3 recording reached the automation event limit");
                } else if let Some(end) = self.release
                    && event
                        .clock
                        .performance_frame
                        .saturating_sub(end.performance_frame)
                        >= join_within
                {
                    self.breaks.push((self.events.len(), end));
                }
            }
            self.events.push(event);
        }
        self.release = (input.released && !self.latch).then_some(input.clock);
        Ok(())
    }

    fn intervals(
        &self,
    ) -> impl Iterator<Item = (&[AutomationPassEvent], Option<AutomationPassClock>)> {
        let mut start = 0;
        self.breaks
            .iter()
            .map(|&(i, end)| (i, Some(end)))
            .chain(std::iter::once((self.events.len(), self.release)))
            .map(move |(finish, end)| {
                let events = &self.events[start..finish];
                start = finish;
                (events, end)
            })
    }

    fn edits(
        &self,
        project: &Project,
        now: Option<AutomationPassClock>,
    ) -> Result<Vec<Vst3EditorEdit>, &'static str> {
        let DeviceAutomationTarget::Vst3 { parameter } = self.target.kind else {
            return Err("vst3 automation target changed");
        };
        let intervals = self
            .intervals()
            .map(|(events, release)| {
                let last = events.last().ok_or("empty vst3 automation take")?.clock;
                let end = release
                    .or(now)
                    .filter(|end| end.performance_frame > last.performance_frame)
                    .or_else(|| {
                        crate::editor::automation_modes::toggle_end(last, project.loop_region())
                    })
                    .ok_or("vst3 recording exceeds the timeline")?;
                Ok::<_, &'static str>((events, end))
            })
            .collect::<Result<Vec<_>, _>>()?;
        vst3_editor_edits(
            project,
            self.target.device,
            parameter,
            self.base,
            self.discrete,
            intervals,
        )
    }
}

pub(super) enum EditorCommit {
    Curve(Target, Vec<AutomationPoint>),
    Pass(AutomationPassCommit),
}

pub(super) fn editor_pass(
    takes: &[EditorTake],
    project: &Project,
    now: Option<AutomationPassClock>,
) -> Result<EditorCommit, &'static str> {
    use hex_project::AutomationCommand;
    let mut automation_commands = Vec::new();
    for take in takes {
        let target = take.target;
        for edit in take.edits(project, now)? {
            automation_commands.push(match edit {
                Vst3EditorEdit::Overlay(command) => command,
                Vst3EditorEdit::Curve(points) if takes.len() == 1 => {
                    // Preserve the single lane's preview through its worker receipt.
                    return Ok(EditorCommit::Curve(target, points));
                }
                Vst3EditorEdit::Curve(points) => match target.inside {
                    Some(track) => AutomationCommand::ReplaceGroupDeviceAutomation {
                        track,
                        device: target.device,
                        target: target.kind,
                        points,
                    }
                    .into(),
                    None => AutomationCommand::ReplaceDeviceAutomationTarget {
                        device: target.device,
                        target: target.kind,
                        points,
                    }
                    .into(),
                },
            });
        }
    }
    Ok(EditorCommit::Pass(AutomationPassCommit {
        automation_commands,
        mode_downgrade: None,
    }))
}

impl EditorView {
    pub(in crate::editor) fn observe_plugin_editor_input(
        &mut self,
        input: Option<&PluginEditorInput>,
    ) -> (bool, &'static str) {
        if !self.automation_record_active()
            || self.device_panel.gesture.snapshot().is_some()
            || self.persistence.automation_close_preflight.frozen()
            || self.recording.take_recovery.unresolved()
        {
            return (false, "inactive");
        }
        let Some(input) = input else {
            self.error = Some("vst3 editor recording queue full · recording interrupted".into());
            self.recording.native_automation.finish_plugins();
            self.finish_editor_input(true);
            return (true, "overflow");
        };
        if self
            .audio_status()
            .and_then(|status| status.native_effect_source())
            != Some(input.source)
            || input.source.output_identity != input.binding.root
            || input.source.context.project_generation != self.project_generation
        {
            return (false, "stale_source");
        }
        let recorder = &self.recording.native_automation;
        if !recorder.captures_editor_parameter(input.query.device, input.row.id) {
            if self.device_writes_live_automation(input.query.device)
                == Some(hex_project::AutomationMode::Latch)
            {
                return match self.latch_original_editor(input) {
                    Ok(true) => (true, "latch"),
                    Ok(false) if input.value.is_none() => (false, "latch_release"),
                    Ok(false) => (false, "latch_ignored"),
                    Err(reason) => {
                        self.error = Some(reason.into());
                        (true, "latch_refused")
                    }
                };
            }
            if recorder.has_deferred_or_busy() {
                return (false, "recorder_busy");
            }
        }
        if self.record_editor_input(input) {
            (true, "editor_take")
        } else {
            (false, "editor_ignored")
        }
    }

    /// Called only for a confirmed toggle of the same saved bounds. The
    /// callback may still be delivering the previous revision. Keep both
    /// released intervals and active touches on the original instance.
    pub(in crate::editor) fn editor_touch_loop_installed(&mut self) {
        let lanes = &self.tracks.automation_view.devices;
        if lanes.editor_takes.is_empty() || lanes.editor_submission.is_some() {
            return;
        }
        let (Some(state), Some(status)) = (self.state.as_ref(), self.audio_status()) else {
            return;
        };
        let Some(source) = status.recording_source() else {
            return;
        };
        let epoch = status
            .transport_epoch
            .load(std::sync::atomic::Ordering::Acquire);
        if source.context.project_generation != self.project_generation
            || !lanes.editor_takes.iter().all(|take| {
                !take.preview_only
                    && take.transport_epoch == Some(epoch)
                    && take.binding.root == source.output_identity
                    && take.revision.checked_add(1) == Some(state.revision)
                    && (source.context.editor_revision == take.revision
                        || source.context.editor_revision == state.revision)
                    && take
                        .target
                        .current(&state.project, self.project_generation)
                        .is_some()
            })
        {
            return;
        }
        for take in &mut self.tracks.automation_view.devices.editor_takes {
            take.revision = state.revision;
        }
    }

    pub(super) fn record_editor_input(&mut self, input: &PluginEditorInput) -> bool {
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        let transport_epoch = self.audio_status().map(|status| {
            status
                .transport_epoch
                .load(std::sync::atomic::Ordering::Acquire)
        });
        let device = input.query.device;
        let parameter = input.row.id;
        let lanes = &mut self.tracks.automation_view.devices;
        if lanes.editor_submission.is_some() {
            return false;
        }
        let index = lanes.editor_takes.iter().position(|t| {
            t.target.device == device
                && t.target.kind == (DeviceAutomationTarget::Vst3 { parameter })
        });
        let join_within = if let Some(index) = index {
            let take = &lanes.editor_takes[index];
            if take.binding != input.binding
                || take.transport_epoch != transport_epoch
                || take.target.vst3_class != input.row.automation_class
                || take.revision != state.revision
                || take.target.generation != self.project_generation
                || take
                    .release
                    .is_some_and(|end| input.clock.performance_frame < end.performance_frame)
            {
                return false;
            }
            if input.value.is_some() && index + 1 != lanes.editor_takes.len() {
                let Some(entry) = Entry::vst3(
                    &state.project,
                    self.project_generation,
                    take.target.owner,
                    device,
                    &input.row,
                ) else {
                    return false;
                };
                lanes.replace_main(entry.target.owner, Some(entry));
                let take = lanes.editor_takes.remove(index);
                lanes.editor_takes.push(take);
                0
            } else {
                // Some controllers bracket each movement separately. Join
                // only adjacent callbacks on the same uninterrupted target.
                u64::from(state.project.sample_rate()) / 10
            }
        } else {
            if input.value.is_none() || lanes.pending.is_some() || lanes.read_pending.is_some() {
                return false;
            }
            let Some(location) = state.project.device_location(device) else {
                return false;
            };
            let owner = match location.owner {
                hex_project::DeviceOwner::Track(id) => Owner::Track(id),
                hex_project::DeviceOwner::Return(id) => Owner::Return(id),
                hex_project::DeviceOwner::Source(id) => {
                    let Some(receiver) = state
                        .project
                        .native_source(id)
                        .and_then(hex_project::NativeSource::receiver)
                    else {
                        return false;
                    };
                    Owner::Track(receiver)
                }
                hex_project::DeviceOwner::Main => Owner::Main,
            };
            let Some(entry) = Entry::vst3(
                &state.project,
                self.project_generation,
                owner,
                device,
                &input.row,
            ) else {
                return false;
            };
            let Ok(base) = AutomationValue::new(entry.base) else {
                return false;
            };
            let Some(mode) = self.device_writes_live_automation(device) else {
                return false;
            };
            let lanes = &mut self.tracks.automation_view.devices;
            if lanes.editor_takes.len() >= MAX_CONCURRENT_PASS_LANES {
                self.error = Some("vst3 recording reached the automation lane limit".into());
                return false;
            }
            let preview_only = self
                .recording
                .native_automation
                .captures_editor_parameter(device, parameter);
            if lanes
                .editor_takes
                .iter()
                .any(|take| take.preview_only != preview_only)
            {
                return false;
            }
            lanes.editor_takes.push(EditorTake {
                target: entry.target,
                revision: state.revision,
                binding: input.binding,
                transport_epoch,
                base,
                discrete: entry.is_discrete(),
                latch: mode.holds_after_release(),
                preview_only,
                breaks: Vec::new(),
                events: Vec::new(),
                release: None,
            });
            lanes.replace_main(owner, Some(entry));
            self.show_recording_automation();
            0
        };
        let takes = &mut self.tracks.automation_view.devices.editor_takes;
        // A release can arrive after a different device has taken focus.
        let take = if input.value.is_none() {
            index.and_then(|i| takes.get_mut(i))
        } else {
            takes.last_mut()
        };
        let Some(take) = take else {
            return false;
        };
        if let Err(reason) = take.record(input, join_within) {
            self.error = Some(reason.into());
            self.finish_editor_input(true);
        }
        true
    }

    pub(in crate::editor) fn finish_editor_input(&mut self, force: bool) -> bool {
        let lanes = &self.tracks.automation_view.devices;
        if matches!(lanes.editor_submission, Some(EditorSubmission::Pending(_))) {
            return false;
        }
        let takes = &lanes.editor_takes;
        let (Some(first), Some(state)) = (takes.first(), self.state.as_ref()) else {
            return false;
        };
        if first.preview_only {
            if self.recording.native_automation.busy() && first.revision == state.revision {
                return false;
            }
            self.tracks.automation_view.devices.editor_takes.clear();
            return true;
        }
        if takes.iter().any(|t| {
            t.revision != state.revision
                || t.target
                    .current(&state.project, self.project_generation)
                    .is_none()
        }) {
            self.tracks.automation_view.devices.editor_takes.clear();
            self.tracks.automation_view.devices.editor_submission = None;
            self.error = Some("vst3 recording target changed · recording interrupted".into());
            return true;
        }
        // Keep the source revision stable across plug-in focus changes.
        // Publishing each End separately can strand the next gesture.
        if (!force && (self.automation_record_active() || lanes.editor_submission.is_some()))
            || self.edit_pending()
            || self.tracks.automation_view.devices.pending.is_some()
            || self.tracks.automation_view.devices.read_pending.is_some()
        {
            return false;
        }
        let now = self.current_pass_clock();
        match editor_pass(takes, &state.project, now) {
            Ok(EditorCommit::Curve(target, points)) => {
                self.tracks.automation_view.devices.editor_takes.clear();
                self.submit_device_automation(target, points)
            }
            Ok(EditorCommit::Pass(pass)) => {
                self.tracks.automation_view.devices.editor_submission = Some(
                    EditorSubmission::Pending(Receipt::new(self.project_generation)),
                );
                self.service.finish_arrangement_automation_audition();
                if !self.enqueue(Request::CommitAutomationPass {
                    project_generation: self.project_generation,
                    revision: state.revision,
                    pass,
                }) {
                    self.tracks.automation_view.devices.editor_submission =
                        Some(EditorSubmission::Retained);
                }
            }
            Err(reason) => {
                self.tracks.automation_view.devices.editor_takes.clear();
                self.tracks.automation_view.devices.editor_submission = None;
                self.error = Some(reason.into());
            }
        }
        true
    }

    pub(in crate::editor) fn visit_editor_input(
        &self,
        target: Target,
        revision: u64,
        segment: &mut impl FnMut((u64, f32), (u64, f32)),
    ) -> Option<(u64, f32)> {
        let take = self
            .tracks
            .automation_view
            .devices
            .editor_takes
            .iter()
            .find(|t| t.target == target && t.revision == revision)?;
        let mut tip = None;
        for (events, release) in take.intervals() {
            for pair in events.windows(2) {
                let (a, b) = (pair[0], pair[1]);
                if a.clock.loop_pass == b.clock.loop_pass {
                    let from = (a.clock.content_frame, a.value);
                    let to = (b.clock.content_frame, b.value);
                    if take.discrete {
                        segment(from, (to.0, a.value));
                        segment((to.0, a.value), to);
                    } else {
                        segment(from, to);
                    }
                }
            }
            let last = events.last()?;
            let start = (last.clock.content_frame, last.value);
            tip = Some(start);
            if let Some(end) = release.or_else(|| self.current_pass_clock())
                && end.loop_pass == last.clock.loop_pass
                && end.content_frame > start.0
            {
                segment(start, (end.content_frame, last.value));
                tip = Some((end.content_frame, last.value));
            }
        }
        tip
    }
}
