//! Original-editor moves arrive after successful SDK processing. Keep them
//! separate from the disposable last-touch guide and the explicitly armed
//! draft writer. Session projects the pass, then the ordinary lane receipt
//! owns the preview until canonical publication.
use super::*;
use hex_editor_backend::PluginEditorInput;
use hex_session::automation_pass::{
    AutomationPassClock, AutomationPassEvent, MAX_EVENTS_PER_PASS_LANE, Vst3EditorEdit,
    vst3_editor_edit,
};

pub(super) struct EditorTake {
    target: Target,
    revision: u64,
    binding: hex_lattice_contract::ForeignProcessorBinding,
    base: AutomationValue,
    discrete: bool,
    latch: bool,
    preview_only: bool,
    events: Vec<AutomationPassEvent>,
    release: Option<AutomationPassClock>,
}

impl EditorTake {
    fn record(&mut self, input: &PluginEditorInput) -> Result<(), &'static str> {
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
                }
            }
            if self.events.len() >= MAX_EVENTS_PER_PASS_LANE {
                return Err("vst3 recording reached the automation event limit");
            }
            self.events.push(event);
        }
        self.release = (input.released && !self.latch).then_some(input.clock);
        Ok(())
    }

    fn edit(
        &self,
        project: &Project,
        now: Option<AutomationPassClock>,
    ) -> Result<Vst3EditorEdit, &'static str> {
        let last = self
            .events
            .last()
            .ok_or("empty vst3 automation take")?
            .clock;
        let end = self
            .release
            .or(now)
            .filter(|end| end.performance_frame > last.performance_frame)
            .or_else(|| crate::editor::automation_modes::toggle_end(last, project.loop_region()))
            .ok_or("vst3 recording exceeds the timeline")?;
        let DeviceAutomationTarget::Vst3 { parameter } = self.target.kind else {
            return Err("vst3 automation target changed");
        };
        vst3_editor_edit(
            project,
            self.target.device,
            parameter,
            self.base,
            self.discrete,
            &self.events,
            end,
        )
    }
}

impl EditorView {
    pub(in crate::editor) fn observe_plugin_editor_input(
        &mut self,
        input: Option<&PluginEditorInput>,
    ) -> bool {
        if !self.automation_record_active()
            || self.device_panel.gesture.snapshot().is_some()
            || self.persistence.automation_close_preflight.frozen()
            || self.recording.take_recovery.unresolved()
        {
            return false;
        }
        let Some(input) = input else {
            self.error = Some("vst3 editor recording queue full · recording interrupted".into());
            self.recording.native_automation.finish_plugins();
            self.finish_editor_input(true);
            return true;
        };
        if self
            .audio_status()
            .and_then(|status| status.native_effect_source())
            != Some(input.source)
            || input.source.output_identity != input.binding.root
            || input.source.context.project_generation != self.project_generation
        {
            return false;
        }
        let recorder = &self.recording.native_automation;
        if !recorder.captures_editor_parameter(input.query.device, input.row.id) {
            if self.device_writes_live_automation(input.query.device)
                == Some(hex_project::AutomationMode::Latch)
            {
                return match self.latch_original_editor(input) {
                    Ok(changed) => changed,
                    Err(reason) => {
                        self.error = Some(reason.into());
                        true
                    }
                };
            }
            if recorder.has_deferred_or_busy() {
                return false;
            }
        }
        self.record_editor_input(input)
    }

    pub(super) fn record_editor_input(&mut self, input: &PluginEditorInput) -> bool {
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        let device = input.query.device;
        let parameter = input.row.id;
        let lanes = &mut self.tracks.automation_view.devices;
        if lanes.editor_take.is_none() {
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
            lanes.editor_take = Some(EditorTake {
                target: entry.target,
                revision: state.revision,
                binding: input.binding,
                base,
                discrete: entry.is_discrete(),
                latch: mode.holds_after_release(),
                preview_only: self
                    .recording
                    .native_automation
                    .captures_editor_parameter(device, parameter),
                events: Vec::new(),
                release: None,
            });
            lanes.replace_main(owner, Some(entry));
            self.show_recording_automation();
        }
        let Some(take) = self.tracks.automation_view.devices.editor_take.as_mut() else {
            return false;
        };
        if take.binding != input.binding
            || take.target.device != device
            || take.target.kind != (DeviceAutomationTarget::Vst3 { parameter })
            || take.target.vst3_class != input.row.automation_class
        {
            return false;
        }
        if let Err(reason) = take.record(input) {
            self.error = Some(reason.into());
            self.finish_editor_input(true);
        }
        true
    }

    pub(in crate::editor) fn finish_editor_input(&mut self, force: bool) -> bool {
        let Some(take) = self.tracks.automation_view.devices.editor_take.as_ref() else {
            return false;
        };
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        if take.preview_only {
            if self.recording.native_automation.busy() && take.revision == state.revision {
                return false;
            }
            self.tracks.automation_view.devices.editor_take = None;
            return true;
        }
        if take.revision != state.revision
            || take
                .target
                .current(&state.project, self.project_generation)
                .is_none()
        {
            self.tracks.automation_view.devices.editor_take = None;
            self.error = Some("vst3 recording target changed · recording interrupted".into());
            return true;
        }
        let now = self.current_pass_clock();
        // Some controllers bracket each movement separately. Join adjacent
        // callbacks without extending the written interval past actual End.
        if !force
            && self.automation_record_active()
            && take.release.is_none_or(|end| {
                now.is_none_or(|clock| {
                    clock
                        .performance_frame
                        .saturating_sub(end.performance_frame)
                        < u64::from(state.project.sample_rate()) / 10
                })
            })
        {
            return false;
        }
        if self.edit_pending()
            || self.tracks.automation_view.devices.pending.is_some()
            || self.tracks.automation_view.devices.read_pending.is_some()
        {
            return false;
        }
        let target = take.target;
        let edit = take.edit(&state.project, now);
        self.tracks.automation_view.devices.editor_take = None;
        match edit {
            Ok(Vst3EditorEdit::Curve(points)) => self.submit_device_automation(target, points),
            Ok(Vst3EditorEdit::Overlay(command)) => {
                self.enqueue(Request::Edit(command));
            }
            Err(reason) => self.error = Some(reason.into()),
        }
        true
    }

    pub(in crate::editor) fn visit_editor_input(
        &self,
        target: Target,
        revision: u64,
        segment: &mut impl FnMut((u64, f32), (u64, f32)),
    ) -> Option<(u64, f32)> {
        let take = self.tracks.automation_view.devices.editor_take.as_ref()?;
        if take.target != target || take.revision != revision {
            return None;
        }
        for pair in take.events.windows(2) {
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
        let last = take.events.last()?;
        let tip = (last.clock.content_frame, last.value);
        if let Some(end) = take.release.or_else(|| self.current_pass_clock())
            && end.loop_pass == last.clock.loop_pass
            && end.content_frame > tip.0
        {
            segment(tip, (end.content_frame, last.value));
            return Some((end.content_frame, last.value));
        }
        Some(tip)
    }
}
