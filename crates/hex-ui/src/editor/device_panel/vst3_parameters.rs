//! View-local panels for exact hosted VST3 controller sources. Persisted rows
//! supply names and order only. Native Perform receipts can advance the knob's
//! display. Fresh controller pages authorize new edits. A held pointer uses
//! the admitted numeric gesture and Session key through its terminal.
use super::*;
use gpui::{Entity, Subscription, UniformListScrollHandle, uniform_list};
use hex_audio::prepared::AppliedAudioSource;
use hex_engine::AudioSourceContext;
use hex_session::device_gesture::{GestureKey, PluginParameterOrigin, PluginParameterValue};
use hex_session::service::{
    PluginParameterConversion, PluginParameterConversionQuery, PluginParameterConversionResult,
    PluginParameterQuery, PluginParameterResult, PluginParameterRow, PluginParameterText,
};
use hex_widgets::{
    ControlAvailability, NumericControl, NumericControlConfig, NumericControlEvent,
    NumericControlPresentation, NumericEventPhase, NumericGestureId, NumericScale, NumericSpec,
    NumericTextRequest, NumericTextRequestId, TextInput, Toggle, ToggleAppearance, ToggleChanged,
    ToggleConfig,
};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeSet, HashMap},
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

const PAGE_REFRESH_INTERVAL: Duration = Duration::from_millis(250);
const MAX_IDLE_PAGE_REFRESH_INTERVAL: Duration = Duration::from_secs(2);
pub(super) const TOGGLE_BURST_SETTLE_DELAY: Duration = Duration::from_millis(250);

pub(super) fn idle_page_refresh_interval(unchanged_polls: u8) -> Duration {
    let shift = u32::from(unchanged_polls.saturating_sub(1).min(3));
    PAGE_REFRESH_INTERVAL
        .saturating_mul(1_u32 << shift)
        .min(MAX_IDLE_PAGE_REFRESH_INTERVAL)
}
const MAX_AUTOMATIC_RETRIES: u8 = 3;
const MAX_CACHED_STEPS: u32 = 64;
const MAX_FORMATTED_STEP_ENTRIES: usize = 512;
const MAX_UNSUPPORTED_FORMAT_ENTRIES: usize = 512;

pub(super) fn is_toggle_parameter(steps: u32) -> bool {
    steps == 1
}

pub(super) fn toggle_checked(normalized: f64) -> bool {
    normalized >= 0.5
}

pub(super) fn toggle_label(checked: bool, display: Option<&str>) -> &str {
    match display {
        Some(text) if !text.is_empty() => text,
        _ if checked => "on",
        _ => "off",
    }
}

pub(super) fn step_index_from_normalized(steps: u32, normalized: f64) -> u32 {
    if steps == 0 {
        return 0;
    }
    let max = f64::from(steps);
    (normalized.clamp(0.0, 1.0) * max).round().clamp(0.0, max) as u32
}

pub(super) fn control_value_from_normalized(steps: u32, normalized: f64) -> f64 {
    if steps > 1 {
        f64::from(step_index_from_normalized(steps, normalized))
    } else {
        normalized.clamp(0.0, 1.0)
    }
}

pub(super) fn normalized_from_control_value(steps: u32, value: f64) -> f64 {
    if steps > 1 {
        let max = f64::from(steps);
        (value.round().clamp(0.0, max) / max).clamp(0.0, 1.0)
    } else {
        value.clamp(0.0, 1.0)
    }
}

#[derive(Clone)]
pub(super) enum ParameterControl {
    Numeric(Entity<NumericControl>),
    Toggle(Entity<Toggle>),
}

impl ParameterControl {
    pub(super) fn entity_id(&self) -> gpui::EntityId {
        match self {
            Self::Numeric(control) => control.entity_id(),
            Self::Toggle(toggle) => toggle.entity_id(),
        }
    }

    pub(super) fn as_numeric(&self) -> Option<&Entity<NumericControl>> {
        match self {
            Self::Numeric(control) => Some(control),
            Self::Toggle(_) => None,
        }
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) fn as_toggle(&self) -> Option<&Entity<Toggle>> {
        match self {
            Self::Toggle(toggle) => Some(toggle),
            Self::Numeric(_) => None,
        }
    }

    pub(super) fn is_interacting(&self, cx: &App) -> bool {
        match self {
            Self::Numeric(control) => control.read(cx).is_interacting(),
            Self::Toggle(_) => false,
        }
    }

    pub(super) fn is_editing(&self, cx: &App) -> bool {
        match self {
            Self::Numeric(control) => control.read(cx).is_editing(),
            Self::Toggle(_) => false,
        }
    }

    #[cfg(feature = "ui-test-support")]
    pub(super) fn normalized_value(&self, steps: u32, cx: &App) -> f64 {
        match self {
            Self::Numeric(control) => {
                normalized_from_control_value(steps, control.read(cx).value())
            }
            Self::Toggle(toggle) => {
                if toggle.read(cx).checked() {
                    1.0
                } else {
                    0.0
                }
            }
        }
    }

    pub(super) fn set_external_state(
        &self,
        steps: u32,
        normalized: f64,
        display: Option<&str>,
        cx: &mut Context<EditorView>,
    ) {
        match self {
            Self::Numeric(control) => {
                let value = control_value_from_normalized(steps, normalized);
                control.update(cx, |control, cx| {
                    let _ = control.set_external_value(value, cx);
                    if let Some(display) = display
                        && !display.is_empty()
                    {
                        let _ = control.set_external_display(value, display, cx);
                    }
                });
            }
            Self::Toggle(toggle) => {
                let checked = toggle_checked(normalized);
                let label = toggle_label(checked, display);
                toggle.update(cx, |toggle, cx| {
                    toggle.set_checked(checked, cx);
                    toggle.set_label(theme::text(hex_session::service::text::verbatim(label)), cx);
                });
            }
        }
    }

    pub(super) fn set_external_display_for_current(
        &self,
        display: &str,
        cx: &mut Context<EditorView>,
    ) {
        if display.is_empty() {
            return;
        }
        match self {
            Self::Numeric(control) => {
                control.update(cx, |control, cx| {
                    let value = control.value();
                    let _ = control.set_external_display(value, display, cx);
                });
            }
            Self::Toggle(toggle) => {
                toggle.update(cx, |toggle, cx| {
                    toggle.set_label(
                        theme::text(hex_session::service::text::verbatim(display)),
                        cx,
                    );
                });
            }
        }
    }

    pub(super) fn set_availability(
        &self,
        availability: ControlAvailability,
        cx: &mut Context<EditorView>,
    ) {
        match self {
            Self::Numeric(control) => {
                control.update(cx, |control, cx| control.set_availability(availability, cx));
            }
            Self::Toggle(toggle) => {
                toggle.update(cx, |toggle, cx| toggle.set_availability(availability, cx));
            }
        }
    }

    pub(super) fn set_refresh_availability(
        &self,
        row: &PluginParameterRow,
        cx: &mut Context<EditorView>,
    ) {
        match self {
            Self::Numeric(control) => {
                control.update(cx, |control, cx| set_refresh_availability(control, row, cx));
            }
            Self::Toggle(toggle) => {
                toggle.update(cx, |toggle, cx| {
                    if row.metadata_revision == 0 || row.editable {
                        toggle.set_availability(ControlAvailability::Busy, cx);
                    } else {
                        toggle.set_enabled(false, cx);
                    }
                });
            }
        }
    }

    pub(super) fn set_external_style(
        &self,
        style: hex_widgets::ControlStyle,
        cx: &mut Context<EditorView>,
    ) {
        match self {
            Self::Numeric(control) => {
                control.update(cx, |control, cx| {
                    let _ = control.set_external_style(style, cx);
                });
            }
            Self::Toggle(toggle) => {
                toggle.update(cx, |toggle, cx| {
                    let _ = toggle.set_external_style(style, cx);
                });
            }
        }
    }

    pub(super) fn into_slot_element(self) -> gpui::AnyElement {
        match self {
            Self::Numeric(control) => control.into_any_element(),
            Self::Toggle(toggle) => div()
                .w(px(hex_widgets::MICRO_DIAL_WIDTH))
                .h(px(hex_widgets::MICRO_DIAL_HEIGHT))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .px(px(2.0))
                .child(toggle)
                .into_any_element(),
        }
    }
}

mod cache;
mod row_projection;
mod scrollbar;
use row_projection::{
    PAGE_SIZE, TouchObservation, display_only, fresh_touch_row, is_refresh_yield, matching_page,
    matching_rows, refresh_page,
};

#[derive(Default)]
pub(super) struct State {
    serial: u64,
    reconciled: Option<(AudioSourceContext, Option<u64>)>,
    panels: HashMap<DeviceId, Panel>,
    in_flight: Option<(PluginParameterQuery, AppliedAudioSource)>,
    deferred_result: Option<(PluginParameterResult, u64)>,
    conversion: Option<PendingConversion>,
    live_format: Option<PendingFormat>,
    queued_format: Option<QueuedFormat>,
    conversion_result: Option<(PluginParameterConversionResult, u64)>,
    conversion_error: Option<String>,
    pending_toggle_commit: Option<PendingToggleCommit>,
    last_touched_device: Option<DeviceId>,
    reported_status: Option<ReportedStatus>,
}

impl State {
    pub(super) fn has_pending_draft(&self, cx: &App) -> bool {
        self.conversion.is_some()
            || self
                .panels
                .values()
                .any(|panel| panel.has_pending_draft(cx))
    }

    pub(super) fn has_pending_text_edit(&self, cx: &App) -> bool {
        self.conversion.is_some()
            || self
                .panels
                .values()
                .any(|panel| panel.has_pending_text_edit(cx))
    }

    pub(super) fn cancel_text_edits(&mut self, cx: &mut App) {
        self.conversion = None;
        for panel in self.panels.values() {
            for knob in panel
                .knobs
                .values()
                .chain(panel.follow_knob.iter().map(|(_, knob)| knob))
            {
                if let ParameterControl::Numeric(control) = &knob.control
                    && control.read(cx).is_editing()
                {
                    control.update(cx, |numeric, cx| numeric.cancel(cx));
                }
            }
        }
    }

    pub(super) fn has_active_control(&self, device: DeviceId, cx: &App) -> bool {
        self.conversion
            .as_ref()
            .is_some_and(|pending| pending.origin.device == device)
            || self
                .panels
                .get(&device)
                .is_some_and(|panel| panel.has_pending_draft(cx))
    }
}
struct PendingConversion {
    query: PluginParameterConversionQuery,
    source: AppliedAudioSource,
    origin: PluginParameterOrigin,
    control: Entity<NumericControl>,
    draft: NumericTextRequestId,
}
struct PendingFormat {
    query: PluginParameterConversionQuery,
    source: AppliedAudioSource,
    steps: u32,
}
#[derive(Clone)]
pub(in crate::editor) struct QueuedFormat {
    pub(in crate::editor) device: DeviceId,
    pub(in crate::editor) source: hex_lattice_contract::ForeignProcessorBinding,
    pub(in crate::editor) output_identity: u64,
    pub(in crate::editor) context: AudioSourceContext,
    pub(in crate::editor) parameter: u32,
    pub(in crate::editor) steps: u32,
    pub(in crate::editor) normalized: f64,
}
struct PendingToggleCommit {
    device: DeviceId,
    parameter: u32,
    is_follow: bool,
    key: GestureKey,
    normalized: f64,
    serial: u64,
}
struct DragPreview {
    source: hex_lattice_contract::ForeignProcessorBinding,
    parameter: u32,
    normalized: f64,
    display: String,
}
#[derive(Clone, PartialEq, Eq)]
struct ReportedStatus {
    device: u64,
    message: String,
    error: Option<String>,
}
struct LiveTouchValue {
    touch: TouchObservation,
    value: PluginParameterValue,
    sequence: u64,
    formatted: String,
}

struct Panel {
    owner: super::DevicePanelOwner,
    key: String,
    cache_path: PathBuf,
    cache_loading: bool,
    cache_write_pending: bool,
    cache_needs_save: bool,
    cache_error: Option<String>,
    query: PluginParameterQuery,
    complete_inventory: Option<AppliedAudioSource>,
    source: Option<hex_lattice_contract::ForeignProcessorBinding>,
    descriptor_signature: Option<[u8; 32]>,
    total: Option<u16>,
    result: Option<Arc<Vec<PluginParameterRow>>>,
    matched: Arc<Vec<usize>>,
    filter: String,
    search: Entity<TextInput>,
    _observe_search: Subscription,
    scroll: UniformListScrollHandle,
    scrollbar: scrollbar::State,
    visible_pages: BTreeSet<u16>,
    priority_page: Option<u16>,
    queued_touch: Option<TouchObservation>,
    live_values: HashMap<u32, LiveTouchValue>,
    formatted_steps: HashMap<(u32, u32), String>,
    format_unsupported: BTreeSet<u32>,
    drag_preview: Option<DragPreview>,
    pending_touch: Option<TouchObservation>,
    last_touched: Option<u32>,
    touch_unavailable: bool,
    follow_knob: Option<(u32, Knob)>,
    placeholder_knob: Option<Entity<NumericControl>>,
    pending_touch_request: Option<u64>,
    next_page: u16,
    knobs: HashMap<u32, Knob>,
    row_placeholders: HashMap<u32, RowPlaceholder>,
    next_query_at: Instant,
    unchanged_page_polls: u8,
    retry_count: u8,
}

impl Panel {
    fn has_pending_draft(&self, cx: &App) -> bool {
        self.knobs
            .values()
            .chain(self.follow_knob.iter().map(|(_, knob)| knob))
            .any(|knob| knob.control.is_interacting(cx) || knob.control.is_editing(cx))
    }

    fn has_pending_text_edit(&self, cx: &App) -> bool {
        self.knobs
            .values()
            .chain(self.follow_knob.iter().map(|(_, knob)| knob))
            .any(|knob| knob.control.is_editing(cx))
    }
}
struct Knob {
    source: hex_lattice_contract::ForeignProcessorBinding,
    output: u64,
    name: String,
    default: f64,
    steps: u32,
    control: ParameterControl,
    origin: Rc<Cell<PluginParameterOrigin>>,
    drag: Rc<KnobDrag>,
    _subscription: Subscription,
    _text_observation: Option<Subscription>,
}
struct KnobRenewal<'a> {
    query: PluginParameterQuery,
    row: &'a PluginParameterRow,
    value: f64,
    display: Option<&'a str>,
    enabled: bool,
    active: Option<hex_session::device_gesture::GestureSnapshot>,
    locked_by_terminal: bool,
}

impl Knob {
    fn matches_descriptor(&self, row: &PluginParameterRow) -> bool {
        self.name == row.name && self.default == row.default_normalized && self.steps == row.steps
    }

    fn matches_source(
        &self,
        source: hex_lattice_contract::ForeignProcessorBinding,
        query: PluginParameterQuery,
        row: &PluginParameterRow,
    ) -> bool {
        self.source == source
            && self.output == query.output_identity
            && self.matches_descriptor(row)
    }

    fn owns(&self, key: GestureKey) -> bool {
        self.drag
            .borrow()
            .as_ref()
            .is_some_and(|(_, owner)| *owner == key)
    }

    fn pending_value(
        &self,
        active: Option<hex_session::device_gesture::GestureSnapshot>,
    ) -> Option<f64> {
        active
            .filter(|gesture| self.owns(gesture.key))
            .and_then(|gesture| gesture.plugin_value)
            .map(PluginParameterValue::normalized)
    }

    fn renew(
        &self,
        renewal: KnobRenewal<'_>,
        cx: &mut Context<EditorView>,
    ) -> Option<ParameterControl> {
        let KnobRenewal {
            query,
            row,
            value,
            display,
            enabled,
            active,
            locked_by_terminal,
        } = renewal;
        self.origin.set(parameter_origin(query, row)?);
        let value = self.pending_value(active).unwrap_or(value);
        let busy = active.is_some_and(|gesture| !self.owns(gesture.key) || locked_by_terminal);
        self.control
            .set_external_state(row.steps, value, display, cx);
        self.control
            .set_availability(ControlAvailability::for_edit(enabled, busy), cx);
        Some(self.control.clone())
    }
}

struct RowPlaceholder {
    name: String,
    default: f64,
    steps: u32,
    control: ParameterControl,
}

/// Metadata reads keep the control poll active without claiming edit custody.
pub(in crate::editor) fn query_pending(view: &EditorView) -> bool {
    view.device_panel.vst3_parameters.in_flight.is_some()
        || view.device_panel.vst3_parameters.deferred_result.is_some()
        || view.device_panel.vst3_parameters.conversion.is_some()
        || view.device_panel.vst3_parameters.live_format.is_some()
        || view.device_panel.vst3_parameters.queued_format.is_some()
        || view
            .device_panel
            .vst3_parameters
            .conversion_result
            .is_some()
}

mod knob_events;
mod knobs;
mod lifecycle;
mod mapping;
mod panel_state;
mod query;
mod query_results;
mod render;
mod touch;

use knob_events::*;
use knobs::*;
pub(in crate::editor) use lifecycle::tick;
use lifecycle::*;
use mapping::*;
pub(super) use mapping::{
    MappingTarget, browser_target_current, browser_targets, has_mapping_target, mapping_label,
    mapping_target, mapping_target_is_current,
};
use query::*;
pub(in crate::editor) use query::{install_conversion_result, install_result};
use query_results::*;
pub(super) use render::{body, pending_body};
pub(in crate::editor) use render::{refresh, refresh_after_gesture};
#[cfg(feature = "ui-test-support")]
pub(in crate::editor) use render::{test_state, test_touch_state};
use touch::*;
pub(in crate::editor) use touch::{hosted_control_is_discrete, touched};

fn mapped_control(
    view: &EditorView,
    device: DeviceId,
    parameter: u32,
    source: hex_lattice_contract::ForeignProcessorBinding,
) -> Option<(&Panel, &Knob)> {
    let panel = view.device_panel.vst3_parameters.panels.get(&device)?;
    if panel.source.is_some_and(|current| current != source)
        || Some(panel.owner) != view.device_panel.owner
    {
        return None;
    }
    let knob = panel.knobs.get(&parameter).or_else(|| {
        panel
            .follow_knob
            .as_ref()
            .filter(|(id, _)| *id == parameter)
            .map(|(_, knob)| knob)
    })?;
    (knob.source == source && knob.output == panel.query.output_identity).then_some((panel, knob))
}

pub(in crate::editor) fn mapped_knob_syncing(
    view: &EditorView,
    device: DeviceId,
    parameter: u32,
    source: hex_lattice_contract::ForeignProcessorBinding,
) -> bool {
    let Some((panel, knob)) = mapped_control(view, device, parameter, source) else {
        return false;
    };
    let gesture = &view.device_panel.gesture;
    if let Some(active) = gesture.snapshot() {
        return knob.owns(active.key) && gesture.has_pending_terminal();
    }
    // A committed value is display-only until its page and control renew.
    panel.retry_count < MAX_AUTOMATIC_RETRIES
        && (panel.source.is_none() || knob.origin.get().context != panel.query.context)
}

pub(in crate::editor) fn mapped_knob(
    view: &EditorView,
    device: DeviceId,
    parameter: u32,
    source: hex_lattice_contract::ForeignProcessorBinding,
) -> Option<Entity<NumericControl>> {
    let (panel, knob) = mapped_control(view, device, parameter, source)?;
    panel.source?;
    knob.control.as_numeric().cloned()
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests;
