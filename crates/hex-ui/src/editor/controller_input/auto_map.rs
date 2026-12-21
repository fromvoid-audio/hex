//! One view-local mapping. The device panel retains edit authority and gesture ownership.
use super::*;
use hex_lattice_contract::ForeignProcessorBinding;
use hex_midi::{KnobMode, KnobMotion};
use hex_project::DeviceId;
use hex_widgets::NumericControl;

pub(super) struct Mapping {
    pub(super) enabled: bool,
    format: KnobMode,
    target: Option<(u64, Target)>,
}

impl Default for Mapping {
    fn default() -> Self {
        Self {
            enabled: true,
            format: KnobMode::default(),
            target: None,
        }
    }
}

impl Mapping {
    pub(super) fn cycle_format(&mut self) {
        self.format = match self.format {
            KnobMode::Auto => KnobMode::Relative,
            KnobMode::Relative => KnobMode::Offset,
            KnobMode::Offset => KnobMode::Signed,
            KnobMode::Signed => KnobMode::Absolute,
            KnobMode::Absolute => KnobMode::Auto,
        };
    }

    pub(super) fn format_label(&self) -> &'static str {
        match self.format {
            KnobMode::Auto => "knobs · auto",
            KnobMode::Relative => "relative 1 / 127",
            KnobMode::Offset => "relative 65 / 63",
            KnobMode::Signed => "relative 1 / 65",
            KnobMode::Absolute => "absolute · scaled",
        }
    }
}

enum Target {
    Native(gpui::WeakEntity<NumericControl>),
    Plugin(DeviceId, u32, ForeignProcessorBinding),
}

impl ControllerInput {
    fn select_mapping(&mut self, generation: u64, target: Option<Target>) {
        if !self.mapping.enabled && self.mapping.target.is_none() {
            return;
        }
        self.mapping.target = target
            .filter(|_| self.mapping.enabled)
            .map(|t| (generation, t));
        if let Some(handle) = &self.handle {
            handle.configure_knobs(
                self.mapping.target.as_ref().map(|_| self.mapping.format),
                self.channel_filter(),
            );
        }
    }

    pub(super) fn clear_mapping(&mut self) {
        self.select_mapping(0, None);
    }
}

impl EditorView {
    pub(in crate::editor) fn set_auto_mapping(&mut self, enabled: bool) {
        let input = &mut self.recording.controller_input;
        input.mapping.enabled = enabled;
        input.clear_mapping();
    }

    fn finish_other_mapped_plugin(&mut self, next: Option<(DeviceId, u32)>) {
        if let Some(active) = self.device_panel.gesture.snapshot()
            && self.owns_vst3_recording(active.key)
            && !self.device_panel.gesture.has_pending_terminal()
            && let hex_session::device_gesture::GestureTarget::PluginParameter { device, parameter } =
                active.target
            && next != Some((device, parameter))
            && let Some(value) = active.plugin_value
        {
            match self.device_panel.gesture.finish_plugin(value) {
                Ok(()) => {
                    self.pump_device_gesture();
                }
                Err(reason) => self.error = Some(reason.into()),
            }
        }
    }

    pub(in crate::editor) fn map_native_knob(
        &mut self,
        control: Option<gpui::WeakEntity<NumericControl>>,
    ) {
        if control.is_some() {
            self.finish_other_mapped_plugin(None);
        }
        self.recording
            .controller_input
            .select_mapping(self.project_generation, control.map(Target::Native));
    }

    pub(in crate::editor) fn map_plugin_knob(
        &mut self,
        device: DeviceId,
        parameter: u32,
        source: Option<ForeignProcessorBinding>,
    ) {
        if source.is_some() {
            self.finish_other_mapped_plugin(Some((device, parameter)));
            self.recording.native_automation.flush_latch();
        }
        self.recording.controller_input.select_mapping(
            self.project_generation,
            source.map(|s| Target::Plugin(device, parameter, s)),
        );
    }

    pub(in crate::editor) fn mapped_knob(&self) -> Option<Entity<NumericControl>> {
        let (generation, target) = self.recording.controller_input.mapping.target.as_ref()?;
        if *generation != self.project_generation {
            return None;
        }
        match target {
            Target::Native(control) => control.upgrade(),
            Target::Plugin(device, parameter, source) => {
                super::super::device_panel::vst3_parameters::mapped_knob(
                    self, *device, *parameter, *source,
                )
            }
        }
    }

    pub(in crate::editor) fn finishing_mapped_plugin(&self) -> bool {
        self.device_panel.gesture.has_pending_terminal()
            && self
                .device_panel
                .gesture
                .snapshot()
                .is_some_and(|s| self.owns_vst3_recording(s.key))
    }

    pub(in crate::editor) fn drain_mapped_motion(
        &self,
        take: impl FnOnce() -> KnobMotion,
    ) -> KnobMotion {
        if self.finishing_mapped_plugin() || self.recording.native_automation.switching_latch() {
            return KnobMotion::Steps(0);
        }
        // Leave motion in the bounded MIDI accumulator while this exact knob
        // is renewing. Changing target resets the accumulator's epoch.
        if let Some((generation, Target::Plugin(device, parameter, source))) =
            &self.recording.controller_input.mapping.target
            && *generation == self.project_generation
            && super::super::device_panel::vst3_parameters::mapped_knob_syncing(
                self, *device, *parameter, *source,
            )
        {
            return KnobMotion::Steps(0);
        }
        take()
    }

    pub(in crate::editor) fn tick_auto_mapping(&mut self, cx: &mut Context<Self>) {
        let input = &self.recording.controller_input;
        if input.mapping.target.is_none() {
            return;
        }
        let Some(handle) = &input.handle else { return };
        if !input.has_selected_ports() || self.has_strict_blocking_modal() {
            let _ = handle.take_knob_motion();
            return;
        }
        let motion = self.drain_mapped_motion(|| handle.take_knob_motion());
        if motion != KnobMotion::Steps(0)
            && let Some(control) = self.mapped_knob()
        {
            control.update(cx, |knob, cx| match motion {
                KnobMotion::Steps(steps) => knob.adjust_from_controller(steps, cx),
                KnobMotion::Position(value) => knob.set_from_controller(value, cx),
            });
        }
    }
}
