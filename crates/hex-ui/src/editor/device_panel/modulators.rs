//! Native modulator controls. The panel renders canonical assignments and emits
//! revision-bound edits. A selected mapping source is view state only.
mod audio_input;
pub(super) mod curve_editor;
mod target_drag;
pub(in crate::editor) use audio_input::AudioRateInputAction;

pub(super) use target_drag::State as TargetDragState;

use super::*;
use crate::context_menu::{MenuItem, PopupMenu};
use crate::editor::context_menu::EditorContextAction;
use gpui::{AnyElement, Point, SharedString};
use hex_devices::modulation::adsr;
use hex_devices::modulation::ahd_release;
use hex_devices::modulation::audio_rate;
use hex_devices::modulation::button as manual_button;
use hex_devices::modulation::buttons;
use hex_devices::modulation::envelope_follower as follower;
use hex_devices::modulation::lfo;
use hex_devices::modulation::macro_four;
use hex_devices::modulation::macro_value as manual;
use hex_devices::modulation::math;
use hex_devices::modulation::mix;
use hex_devices::modulation::note_counter;
use hex_devices::modulation::note_snapshots;
use hex_devices::modulation::ramp;
use hex_devices::modulation::random_hold as random;
use hex_devices::modulation::{curve, steps};
use hex_lattice_contract::{ParameterId, ParameterModulation};
use hex_project::{
    Device, DeviceAutomationTarget, DeviceModulation, DeviceModulationRoute, Invalid,
    MixerModulationTarget, ModulationAmount, ModulationDestination, ModulationOutputId,
    ModulationRange, ModulationRouteId, ModulationSourceId, Modulator,
};

const DEFAULT_MAPPING_DEPTH: f32 = 0.1;

#[derive(Clone, Copy)]
enum SourceKind {
    Lfo,
    Follower,
    Macro,
    MacroFour,
    Random,
    AudioRate,
    Button,
    Math,
    Buttons,
    Mix,
    NoteCounter,
    NoteSnapshots,
    Ramp,
    AhdRelease,
    Adsr,
    Curve,
    Steps,
}

impl SourceKind {
    const ALL: [Self; 17] = [
        Self::Lfo,
        Self::Follower,
        Self::Macro,
        Self::MacroFour,
        Self::Random,
        Self::AudioRate,
        Self::Button,
        Self::Math,
        Self::Buttons,
        Self::Mix,
        Self::NoteCounter,
        Self::NoteSnapshots,
        Self::Ramp,
        Self::AhdRelease,
        Self::Adsr,
        Self::Curve,
        Self::Steps,
    ];

    fn from_state(state: &NativeDeviceState) -> Option<Self> {
        match state.type_id() {
            lfo::TYPE_ID => Some(SourceKind::Lfo),
            follower::TYPE_ID => Some(SourceKind::Follower),
            manual::TYPE_ID => Some(SourceKind::Macro),
            macro_four::TYPE_ID => Some(SourceKind::MacroFour),
            random::TYPE_ID => Some(SourceKind::Random),
            audio_rate::TYPE_ID => Some(SourceKind::AudioRate),
            manual_button::TYPE_ID => Some(SourceKind::Button),
            math::TYPE_ID => Some(SourceKind::Math),
            buttons::TYPE_ID => Some(SourceKind::Buttons),
            mix::TYPE_ID => Some(SourceKind::Mix),
            note_counter::TYPE_ID => Some(SourceKind::NoteCounter),
            note_snapshots::TYPE_ID => Some(SourceKind::NoteSnapshots),
            ramp::TYPE_ID => Some(SourceKind::Ramp),
            ahd_release::TYPE_ID => Some(SourceKind::AhdRelease),
            adsr::TYPE_ID => Some(SourceKind::Adsr),
            curve::TYPE_ID => Some(SourceKind::Curve),
            steps::TYPE_ID => Some(SourceKind::Steps),
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Lfo => "lfo",
            Self::Follower => "follower",
            Self::Macro => "macro",
            Self::MacroFour => "macro-4",
            Self::Random => "random",
            Self::AudioRate => "audio rate",
            Self::Button => "button",
            Self::Math => "math",
            Self::Buttons => "buttons",
            Self::Mix => "mix",
            Self::NoteCounter => "note counter",
            Self::NoteSnapshots => "note snapshots",
            Self::Ramp => "ramp",
            Self::AhdRelease => "ahd on release",
            Self::Adsr => "adsr",
            Self::Curve => "curve",
            Self::Steps => "steps",
        }
    }

    fn required_outputs(self) -> usize {
        match self {
            Self::MacroFour => macro_four::VALUE_PARAMETERS.len(),
            Self::Buttons => buttons::OUTPUT_COUNT,
            Self::NoteSnapshots => note_snapshots::OUTPUT_COUNT,
            _ => 1,
        }
    }

    fn default_state(
        self,
        identity: u64,
    ) -> Result<NativeDeviceState, hex_lattice_contract::DeviceContractError> {
        match self {
            Self::Lfo => lfo::Settings::default().encode(),
            Self::Follower => follower::Settings::default().encode(),
            Self::AudioRate => audio_rate::default_state(),
            Self::Button => manual_button::encode(false),
            Self::Math => math::Settings::default().encode(),
            Self::Buttons => buttons::Settings::default().encode(),
            Self::Mix => mix::Settings::default().encode(),
            Self::NoteCounter => note_counter::Settings::default().encode(),
            Self::NoteSnapshots => note_snapshots::Settings::default().encode(),
            Self::Ramp => ramp::Settings::default().encode(),
            Self::AhdRelease => ahd_release::Settings::default().encode(),
            Self::Adsr => adsr::Settings::default().encode(),
            Self::Curve => curve::Settings::default().encode(),
            Self::Steps => steps::Settings::default().encode(),
            Self::Macro => manual::Settings::default().encode(),
            Self::MacroFour => macro_four::Settings::default().encode(),
            Self::Random => random::Settings {
                seed: identity,
                ..Default::default()
            }
            .encode(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) struct MappingOutput {
    pub(super) source: ModulationSourceId,
    output: ModulationOutputId,
}

impl MappingOutput {
    pub(in crate::editor) const fn main(source: ModulationSourceId) -> Self {
        Self {
            source,
            output: ModulationOutputId::MAIN,
        }
    }

    fn owns(self, route: &DeviceModulationRoute) -> bool {
        route.source == self.source && route.output == self.output
    }

    fn valid_for(self, slot: &Modulator) -> bool {
        self.source == slot.id
            && match slot.state.type_id() {
                macro_four::TYPE_ID => macro_four::VALUE_PARAMETERS.iter().any(|&parameter| {
                    macro_four::output_for_parameter(parameter) == Some(self.output)
                }),
                buttons::TYPE_ID => buttons::index_for_output(self.output).is_some(),
                note_snapshots::TYPE_ID => note_snapshots::index_for_output(self.output).is_some(),
                _ => self.output == ModulationOutputId::MAIN,
            }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MappingTarget {
    Device(ParameterId),
    Vst3(vst3_parameters::MappingTarget),
    HostGain(HostGainTarget),
    PeerDevice(DeviceId, ParameterId),
    PeerHostGain(DeviceId, HostGainTarget),
    Mixer(MixerModulationTarget),
    Macro(ModulationSourceId),
    MacroFour(ModulationSourceId, ParameterId),
    LfoRate(ModulationSourceId),
    CompositionInput(ModulationSourceId, ParameterId),
}

fn has_external_route(bank: &DeviceModulation, source: ModulationSourceId) -> bool {
    bank.routes().iter().any(|r| {
        r.source == source
            && matches!(
                r.destination,
                ModulationDestination::PeerDevice { .. } | ModulationDestination::Mixer(_)
            )
    })
}

fn per_voice(state: &NativeDeviceState) -> bool {
    match state.type_id() {
        lfo::TYPE_ID => lfo::Settings::decode(state).is_ok_and(|settings| settings.per_voice),
        random::TYPE_ID => random::Settings::decode(state).is_ok_and(|settings| settings.per_voice),
        _ => false,
    }
}

fn voice_source(bank: &DeviceModulation, id: ModulationSourceId) -> bool {
    bank.sources()
        .iter()
        .find(|s| s.id == id)
        .is_some_and(|s| per_voice(&s.state))
}

fn voice_route_allowed(
    device: &Device,
    source: ModulationSourceId,
    destination: ModulationDestination,
) -> bool {
    let bank = device.modulation();
    if let ModulationDestination::Modulator { source: input, .. } = destination
        && voice_source(bank, input)
    {
        return false;
    }
    !voice_source(bank, source)
        || hex_engine::voice_modulation_supported(device, source, Some(destination))
}

fn source_needs_note_events(state: &NativeDeviceState) -> bool {
    match state.type_id() {
        curve::TYPE_ID => {
            curve::Settings::decode(state).is_ok_and(|settings| settings.options.needs_notes())
        }
        steps::TYPE_ID => steps::Settings::decode(state)
            .is_ok_and(|settings| settings.options.trigger != steps::Trigger::Free),
        random::TYPE_ID => random::Settings::decode(state)
            .is_ok_and(|settings| settings.trigger == random::Trigger::Note),
        lfo::TYPE_ID => {
            lfo::Settings::decode(state).is_ok_and(|settings| settings.trigger.needs_notes())
        }
        note_counter::TYPE_ID
        | note_snapshots::TYPE_ID
        | ramp::TYPE_ID
        | ahd_release::TYPE_ID
        | adsr::TYPE_ID => true,
        _ => false,
    }
}

pub(super) fn source_supports_daw_wide_targets(slot: &Modulator) -> bool {
    !matches!(
        slot.state.type_id(),
        follower::TYPE_ID | audio_rate::TYPE_ID
    ) && !source_needs_note_events(&slot.state)
}

pub(super) fn peer_route_would_cycle(
    project: &hex_project::Project,
    source_device: DeviceId,
    target_device: DeviceId,
) -> bool {
    if source_device == target_device {
        return true;
    }
    let mut visited = Vec::new();
    let mut stack = vec![target_device];
    while let Some(current) = stack.pop() {
        if current == source_device {
            return true;
        }
        if visited.contains(&current) {
            continue;
        }
        visited.push(current);
        let Some(device) = project.device(current) else {
            continue;
        };
        for route in device.modulation().routes().iter().filter(|r| r.enabled) {
            if let ModulationDestination::PeerDevice { device: next, .. } = route.destination {
                stack.push(next);
            }
        }
    }
    false
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HostGainTarget {
    Input,
    Output,
}

impl HostGainTarget {
    fn mapping(self) -> (DeviceAutomationTarget, &'static str, &'static str) {
        match self {
            Self::Input => (
                DeviceAutomationTarget::HostInputGain,
                "input-gain",
                "input trim",
            ),
            Self::Output => (
                DeviceAutomationTarget::HostOutputGain,
                "output-gain",
                "output trim",
            ),
        }
    }
}

fn macro_destination(source: ModulationSourceId) -> ModulationDestination {
    ModulationDestination::Modulator {
        source,
        module_type: manual::TYPE_ID,
        parameter: manual::VALUE_PARAMETER,
    }
}

fn macro_four_destination(
    source: ModulationSourceId,
    parameter: ParameterId,
) -> ModulationDestination {
    ModulationDestination::Modulator {
        source,
        module_type: macro_four::TYPE_ID,
        parameter,
    }
}

fn composition_destination(
    source: ModulationSourceId,
    module_type: hex_lattice_contract::DeviceTypeId,
    parameter: ParameterId,
) -> ModulationDestination {
    ModulationDestination::Modulator {
        source,
        module_type,
        parameter,
    }
}

fn composition_input_name(
    module_type: hex_lattice_contract::DeviceTypeId,
    parameter: ParameterId,
) -> Option<&'static str> {
    match (module_type, parameter) {
        (math::TYPE_ID, math::INPUT_A) | (mix::TYPE_ID, mix::INPUT_A) => Some("a"),
        (math::TYPE_ID, math::INPUT_B) | (mix::TYPE_ID, mix::INPUT_B) => Some("b"),
        (mix::TYPE_ID, mix::BLEND) => Some("blend"),
        _ => None,
    }
}

fn lfo_rate_destination(source: ModulationSourceId) -> ModulationDestination {
    ModulationDestination::Modulator {
        source,
        module_type: lfo::TYPE_ID,
        parameter: lfo::RATE_PARAMETER,
    }
}

#[derive(Clone, Copy)]
enum CounterEdit {
    Steps(u16),
    Increment(u16),
    TogglePolarity,
}

#[derive(Clone, Copy)]
enum NoteSnapshotsEdit {
    Glide(u32),
    RemoveNote(u8),
    Paste(note_snapshots::NoteSnapshot),
    Offset {
        pitch: u8,
        output: ModulationOutputId,
        amount: f32,
    },
}

#[derive(Clone, Copy)]
enum RampEdit {
    Duration(u32),
    Curve(ramp::Curve),
    ToggleDirection,
    ToggleLoop,
}

#[derive(Clone, Copy)]
enum AhdEdit {
    Duration {
        segment: usize,
        micros: u32,
    },
    Curve {
        index: usize,
        curve: ahd_release::Curve,
    },
    ToggleSingleTrigger,
}

#[derive(Clone, Copy)]
enum AdsrEdit {
    PreDelay(adsr::PreDelay),
    ToggleDelayUnit,
    Duration { segment: usize, micros: u32 },
    Sustain(f32),
    ToggleSingleTrigger,
}

#[derive(Clone, Copy)]
enum StepsEdit {
    Phase(u16),
    TogglePolarity,
    Swing(u8),
    Trigger(steps::Trigger),
    Time(steps::Timing),
    ToggleTiming,
    Length(usize),
    Value { index: usize, value: i16 },
    CycleDirection,
}

fn curve_control(curve: ramp::Curve) -> (&'static str, ramp::Curve) {
    match curve {
        ramp::Curve::Linear => ("linear", ramp::Curve::EaseIn),
        ramp::Curve::EaseIn => ("ease in", ramp::Curve::EaseOut),
        ramp::Curve::EaseOut => ("ease out", ramp::Curve::Linear),
    }
}

/// Only immutable, approved templates may outlive the menu. The state is
/// copied into the project on insertion and edited independently thereafter.
#[derive(Clone, Copy)]
struct SourceChoice {
    kind: SourceKind,
    preset: Option<&'static NativeDeviceState>,
}

impl SourceChoice {
    fn builtin(kind: SourceKind) -> Self {
        Self { kind, preset: None }
    }
    fn installed(state: &'static NativeDeviceState) -> Option<Self> {
        Some(Self {
            kind: SourceKind::from_state(state)?,
            preset: Some(state),
        })
    }
}

#[derive(Clone, Copy)]
enum Edit {
    Add(SourceChoice),
    ToggleSource(ModulationSourceId),
    ToggleButton(ModulationSourceId),
    ToggleButtons(MappingOutput),
    ButtonSmoothing(ModulationSourceId, u32),
    NoteCounter(ModulationSourceId, CounterEdit),
    NoteSnapshots(ModulationSourceId, NoteSnapshotsEdit),
    Ramp(ModulationSourceId, RampEdit),
    AhdRelease(ModulationSourceId, AhdEdit),
    Adsr(ModulationSourceId, AdsrEdit),
    Curve(ModulationSourceId, curve::Settings),
    Steps(ModulationSourceId, StepsEdit),
    DuplicateSource(ModulationSourceId),
    RemoveSource(ModulationSourceId),
    Rate(ModulationSourceId, f64),
    LfoPhase(ModulationSourceId, f64),
    Sync(ModulationSourceId),
    LfoShape(ModulationSourceId, lfo::Waveform),
    LfoSettings(ModulationSourceId, lfo::Settings),
    MacroValue(ModulationSourceId, f32),
    SetMacroValue(ModulationSourceId, f32),
    MacroFourValue(ModulationSourceId, ParameterId, f32),
    CompositionValue(ModulationSourceId, ParameterId, f32),
    MathOperation(ModulationSourceId, math::Operation),
    AudioInput(ModulationSourceId, audio_rate::Settings),
    AudioInputTrack(ModulationSourceId, Option<TrackId>),
    FollowerInput(ModulationSourceId, follower::Settings),
    RandomSettings(ModulationSourceId, random::Settings),
    Reseed(ModulationSourceId),
    Map(MappingOutput, MappingTarget, f32),
    Remap(ModulationRouteId, MappingTarget),
    Scale(ModulationSourceId, f32),
    SetDepth(ModulationRouteId, f32),

    Range(ModulationRouteId),
    ToggleRoute(ModulationRouteId),
    RemoveRoute(ModulationRouteId),
}

#[derive(Clone, Copy)]
struct ModulatorTarget {
    generation: u64,
    revision: u64,
    owner: Option<DevicePanelOwner>,
    device: DeviceId,
}

impl ModulatorTarget {
    fn current(self, view: &EditorView) -> bool {
        self.generation == view.project_generation
            && self.owner == view.device_panel.owner
            && view.state.as_ref().is_some_and(|state| {
                state.revision == self.revision && state.project.device(self.device).is_some()
            })
    }
}

#[derive(Clone, Copy)]
pub(in crate::editor) struct AddModulatorAction {
    target: ModulatorTarget,
    choice: SourceChoice,
}

impl AddModulatorAction {
    pub(in crate::editor) fn current(self, view: &EditorView) -> bool {
        self.target.current(view)
    }

    pub(in crate::editor) fn perform(self, view: &mut EditorView) {
        if self.current(view) {
            let ModulatorTarget {
                generation,
                revision,
                device,
                ..
            } = self.target;
            submit(view, generation, revision, device, Edit::Add(self.choice));
        }
    }
}

fn open_add_menu(
    view: &mut EditorView,
    target: ModulatorTarget,
    allow_audio_input: bool,
    position: Point<Pixels>,
    window: &mut Window,
    cx: &mut Context<EditorView>,
) {
    if !target.current(view) || !finalize_controls(view, cx) {
        return;
    }
    let Some(state) = &view.state else {
        return;
    };
    let project = &state.project;
    let Some(device) = project.device(target.device) else {
        return;
    };
    let allow_note_events =
        hex_engine::project_device_has_modulation_note_events(project, target.device);
    let outputs_available = hex_engine::device_available_modulation_outputs(device);
    let builtins = SourceKind::ALL
        .into_iter()
        .map(|kind| (kind.label(), SourceChoice::builtin(kind)));
    let installed = hex_devices::installed_modulators().filter_map(|template| {
        Some((
            template.name.as_str(),
            SourceChoice::installed(&template.state)?,
        ))
    });
    let items = builtins
        .chain(installed)
        .filter(|(_, choice)| choice.kind.required_outputs() <= outputs_available)
        .filter(|(_, choice)| {
            allow_note_events || !choice.preset.is_some_and(source_needs_note_events)
        })
        .filter(|(_, choice)| {
            !choice.preset.is_some_and(per_voice)
                || ModulationSourceId::new(project.next_identity())
                    .is_ok_and(|id| hex_engine::voice_modulation_supported(device, id, None))
        })
        .filter(|(_, choice)| match choice.kind {
            SourceKind::Follower | SourceKind::AudioRate => allow_audio_input,
            SourceKind::NoteCounter
            | SourceKind::NoteSnapshots
            | SourceKind::Ramp
            | SourceKind::AhdRelease
            | SourceKind::Adsr => allow_note_events,
            _ => true,
        })
        .map(|(label, choice)| MenuItem {
            label,
            swatch: None,
            checked: false,
            action: EditorContextAction::AddModulator(AddModulatorAction { target, choice }),
        })
        .collect();
    show_source_menu(view, items, position, window, cx);
}

fn show_source_menu(
    view: &mut EditorView,
    items: Vec<MenuItem<EditorContextAction>>,
    position: Point<Pixels>,
    window: &mut Window,
    cx: &mut Context<EditorView>,
) {
    let selected = items
        .iter()
        .position(|item| item.checked)
        .unwrap_or_default();
    let previous_focus = view
        .interaction
        .context_menu
        .take()
        .and_then(|menu| menu.previous_focus)
        .or_else(|| window.focused(cx));
    let focus = cx.focus_handle();
    window.focus(&focus);
    view.interaction.context_menu = Some(PopupMenu {
        scroll: gpui::ScrollHandle::new(),
        icon_grid: None,
        position,
        items,
        selected,
        focus,
        previous_focus,
    });
    cx.notify();
}

pub(super) struct HostGainMappingAvailability {
    device: DeviceId,
    generation: u64,
    revision: u64,
    stages: HostGainStages,
}

#[derive(Clone, Copy, Default)]
struct HostGainStages {
    input: bool,
    output: bool,
}

impl HostGainStages {
    fn supports(self, stage: HostGainTarget) -> bool {
        match stage {
            HostGainTarget::Input => self.input,
            HostGainTarget::Output => self.output,
        }
    }
}

mod apply;
pub(super) mod live;
pub(super) mod live_shape;
pub(super) mod note_snapshot_capture;
mod overlays;
mod panel;
pub(in crate::editor) use panel::BrowserRemap;
mod source_card;

use apply::*;
pub(in crate::editor) use overlays::mixer_target_overlay;
use overlays::*;
pub(super) use overlays::{affected_color, affected_parameters};
pub(super) use overlays::{target_overlay, vst3_route_destination, vst3_target_overlay};
pub(super) use panel::{
    macro_panel, panel, vst3_instrument_macro_panel, vst3_instrument_panel, vst3_macro_panel,
    vst3_panel,
};
#[cfg(all(test, feature = "ui-test-support"))]
pub(super) use source_card::source_utility_gain_available;
pub(super) use source_card::{SOURCE_EFFECT_CARD_WIDTH, source_effect_card};

fn select_source(view: &mut EditorView, source: Option<(DeviceId, ModulationSourceId)>) {
    view.cancel_modulation_target_drag();
    view.device_panel.note_snapshot_mapping = None;
    view.device_panel.mapping_source = None;
    view.device_panel.selected_modulator = source;
}

fn toggle_mapping(view: &mut EditorView, device: DeviceId, output: MappingOutput) {
    let arm = view.device_panel.mapping_source != Some((device, output));
    select_source(view, Some((device, output.source)));
    view.device_panel.mapping_source = arm.then_some((device, output));
}

gpui::actions!(
    hex_modulator_slot,
    [
        SlotStepUp,
        SlotStepDown,
        SlotSelect,
        SlotExitModMode,
        SlotRemove
    ]
);

pub(in crate::editor) fn bind_keys(cx: &mut gpui::App) {
    cx.bind_keys([
        gpui::KeyBinding::new("up", SlotStepUp, Some("hex_modulator_slot")),
        gpui::KeyBinding::new("right", SlotStepUp, Some("hex_modulator_slot")),
        gpui::KeyBinding::new("down", SlotStepDown, Some("hex_modulator_slot")),
        gpui::KeyBinding::new("left", SlotStepDown, Some("hex_modulator_slot")),
        gpui::KeyBinding::new("enter", SlotSelect, Some("hex_modulator_slot")),
        gpui::KeyBinding::new("escape", SlotExitModMode, Some("hex_modulator_slot")),
        gpui::KeyBinding::new("backspace", SlotRemove, Some("hex_modulator_slot")),
        gpui::KeyBinding::new("delete", SlotRemove, Some("hex_modulator_slot")),
    ]);
}

#[cfg(all(test, not(feature = "ui-test-support")))]
mod tests;
