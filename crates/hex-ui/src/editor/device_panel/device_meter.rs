//! Post-device output metering: stereo peaks and the dynamics readings that
//! device panels draw themselves.
mod logic;
mod scope;

use super::*;
pub(super) use logic::MeterState;
use logic::tooltip_text;
use std::time::Instant;

/// Strip width: both channel bars, their gap and a 2px gutter on each side.
pub(super) const WIDTH: f32 =
    2.0 * hex_widgets::STEREO_PEAK_BAR_WIDTH + hex_widgets::STEREO_PEAK_BAR_GAP + 4.0;

#[derive(Clone, Copy)]
struct DeviceMeterMeta {
    id: DeviceId,
    type_id: hex_lattice_contract::DeviceTypeId,
    input_gain_db: f32,
    output_gain_db: f32,
}

impl DeviceMeterMeta {
    fn from_device(device: &hex_project::Device) -> Self {
        Self {
            id: device.id(),
            type_id: device.state().type_id(),
            input_gain_db: device.state().input_gain_db(),
            output_gain_db: device.state().output_gain_db(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct TooltipKey {
    tooltip_peaks: [u32; 2],
    held: [u32; 2],
    input_gain_db: u32,
    output_gain_db: u32,
}

impl TooltipKey {
    fn new(
        tooltip_peaks: [f32; 2],
        held: [f32; 2],
        input_gain_db: f32,
        output_gain_db: f32,
    ) -> Self {
        Self {
            tooltip_peaks: [tooltip_peaks[0].to_bits(), tooltip_peaks[1].to_bits()],
            held: [held[0].to_bits(), held[1].to_bits()],
            input_gain_db: input_gain_db.to_bits(),
            output_gain_db: output_gain_db.to_bits(),
        }
    }
}

/// Borrow the endpoint only from the currently audible, generation-matched owner.
pub(super) fn audible_meter(
    view: &EditorView,
    id: DeviceId,
    type_id: hex_lattice_contract::DeviceTypeId,
) -> Option<&hex_engine::DeviceMeter> {
    view.audio_pub
        .audible_playback
        .as_ref()
        .filter(|candidate| candidate.project_generation == view.project_generation)
        .filter(|candidate| {
            candidate
                .state
                .project
                .device(id)
                .is_some_and(|audible| audible.state().type_id() == type_id)
        })
        .and_then(|candidate| {
            candidate
                .observation
                .as_ref()
                .and_then(|observation| observation.meter(id.value(), type_id))
                .or_else(|| {
                    candidate
                        .prepared_revision
                        .as_ref()
                        .and_then(|revision| revision.arrangement().device_meter(id.value()))
                        .map(Arc::as_ref)
                })
        })
}

/// True when a healthy Resident output is briefly mid-handoff (e.g. callback
/// applied a preview revision one tick before `ResidentSubmitted` backfilled
/// `observation`) for the exact same project generation and device type.
/// Retaining meter state across that gap prevents 1-frame flashes to zero and
/// wiped held peaks while still resetting on faults, offline audio, or device
/// type replacement.
fn preserves_handoff_source(
    view: &EditorView,
    id: DeviceId,
    type_id: hex_lattice_contract::DeviceTypeId,
) -> bool {
    if view.audio_pub.document_audio_mode != hex_session::DocumentAudioMode::Resident {
        return false;
    }
    let healthy = view.audio_status().is_some_and(|status| {
        !status
            .device_fault
            .load(std::sync::atomic::Ordering::Relaxed)
            && !status
                .render_fault
                .load(std::sync::atomic::Ordering::Relaxed)
            && !status
                .shutdown_complete
                .load(std::sync::atomic::Ordering::Acquire)
    });
    if !healthy {
        return false;
    }
    view.audio_pub
        .audible_playback
        .as_ref()
        .is_some_and(|candidate| {
            candidate.project_generation == view.project_generation
                && candidate.observation.is_none()
                && candidate.prepared_revision.is_none()
                && candidate
                    .state
                    .project
                    .device(id)
                    .is_some_and(|audible| audible.state().type_id() == type_id)
        })
}

pub(super) fn dynamics(
    view: &mut EditorView,
    device: &hex_project::Device,
    audible_routing: Option<u32>,
) -> Option<hex_engine::DynamicsMeter> {
    let id = device.id();
    let type_id = device.state().type_id();
    let source = audible_meter(view, id, type_id);
    let has_source = source.is_some() || preserves_handoff_source(view, id, type_id);
    let reading = source.map(|meter| meter.take_dynamics());
    let playing = view.audio_status().is_some_and(|status| {
        status.playing.load(std::sync::atomic::Ordering::Relaxed)
            && !status
                .render_fault
                .load(std::sync::atomic::Ordering::Relaxed)
    });
    let state = view.device_panel.meter_states.entry(id).or_default();
    state.attach(type_id, has_source);
    let now = Instant::now();
    let elapsed = now.duration_since(state.dynamics_updated).as_secs_f32();
    state.dynamics_updated = now;
    let routing = has_source.then_some(audible_routing).flatten();
    state.update_dynamics(routing, reading, playing, elapsed)
}

/// Live dynamics meter reading borrowed from the committed, audible endpoint.
/// Shared by isolated Compressor and Gate displays; holds no audio reference.
#[derive(Clone, Copy, Debug, Default)]
pub(in crate::editor::device_panel) struct DynamicsReading {
    /// Identity of the borrowed audible endpoint. No reference is retained.
    pub source: usize,
    pub input: f32,
    pub output: f32,
    pub reduction: f32,
    pub detector: f32,
    /// Unsmoothed peaks from this drain for the compressor time plot.
    pub activity: [f32; 2],
}

/// Use the same input/output drain as the inter-device meter strip. Dynamics
/// has its own drain and comes only from the committed, audible endpoint.
pub(super) fn dynamics_reading(
    view: &mut EditorView,
    device: &hex_project::Device,
) -> Option<DynamicsReading> {
    use std::sync::atomic::Ordering::{Acquire, Relaxed};

    let id = device.id();
    let type_id = device.state().type_id();
    let source = audible_meter(view, id, type_id);
    let source_addr = source.map(|meter| std::ptr::from_ref(meter).addr());
    let has_source = source.is_some() || preserves_handoff_source(view, id, type_id);
    // Drain even on Stop so the next play does not inherit an old transient.
    let drained = source.map(hex_engine::DeviceMeter::take_dynamics);
    let playing = view.audio_status().is_some_and(|status| {
        status.playing.load(Relaxed)
            && !status.render_fault.load(Relaxed)
            && !status.device_fault.load(Relaxed)
            && !status.shutdown_complete.load(Acquire)
    });
    let state = view.device_panel.meter_states.entry(id).or_default();
    state.attach(type_id, has_source);
    if let Some(addr) = source_addr {
        state.last_source = Some(addr);
    }
    let now = Instant::now();
    let elapsed = now
        .saturating_duration_since(state.dynamics_updated)
        .as_secs_f32();
    state.dynamics_updated = now;
    let routing = has_source.then_some(0);
    let dynamics = state.update_dynamics(routing, drained, playing, elapsed);
    if !playing {
        return None;
    }
    let source = source_addr.or(if has_source { state.last_source } else { None })?;
    let dynamics = dynamics?;
    Some(DynamicsReading {
        source,
        input: state.input_level,
        output: state.levels[0].max(state.levels[1]),
        reduction: dynamics.reduction_db[0],
        detector: dynamics.post_input_peak,
        activity: drained.map_or([0.0; 2], |meter| {
            [
                meter.post_input_peak.max(0.0),
                meter.reduction_db[0].max(0.0),
            ]
        }),
    })
}

/// Keep repainting while a hovered device meter's slow-decay tooltip peak is
/// still settling, even after transport stops.
pub(in crate::editor) fn tick_hovered(view: &EditorView, cx: &gpui::App) -> bool {
    if !view.audio_detail.clip_view_open || !view.device_panel.active {
        return false;
    }
    let Some(id) = view.surfaces.device_panel.read(cx).state.hovered_meter else {
        return false;
    };
    view.device_panel
        .meter_states
        .get(&id)
        .is_some_and(MeterState::is_decaying)
}

/// Isolated GPUI entity for a single device's stereo output meter and live
/// hover dBFS tooltip. Updating this entity on tick repaints only the hovered
/// meter tooltip without re-executing `EditorView::render`.
pub(in super::super) struct DeviceMeterView {
    scope: Entity<scope::Scope>,
    inline: bool,
    device: DeviceId,
    hover_id: ElementId,
    meter_id: gpui::SharedString,
    levels: [f32; 2],
    held: [f32; 2],
    tooltip_key: TooltipKey,
    tooltip: gpui::SharedString,
    colors: hex_widgets::MeterColors,
    target: Option<hex_widgets::MeterTargetSpec>,
    style: hex_widgets::ControlStyle,
    editor: gpui::WeakEntity<EditorView>,
}

struct DeviceMeterSpec {
    scope: Entity<scope::Scope>,
    inline: bool,
    device: DeviceId,
    levels: [f32; 2],
    held: [f32; 2],
    tooltip_key: TooltipKey,
    tooltip: gpui::SharedString,
    colors: hex_widgets::MeterColors,
    target: Option<hex_widgets::MeterTargetSpec>,
    style: hex_widgets::ControlStyle,
    editor: gpui::WeakEntity<EditorView>,
}

#[derive(Clone, Copy)]
struct MeterThemeSpec {
    colors: hex_widgets::MeterColors,
    target: Option<hex_widgets::MeterTargetSpec>,
    style: hex_widgets::ControlStyle,
}

impl DeviceMeterView {
    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) fn tooltip_for_test(&self) -> &str {
        &self.tooltip
    }

    fn new(spec: DeviceMeterSpec) -> Self {
        let raw = spec.device.value();
        Self {
            scope: spec.scope,
            inline: spec.inline,
            device: spec.device,
            hover_id: ElementId::Name(format!("device-{raw}-output-meter-hover").into()),
            meter_id: format!("device-{raw}-output-meter").into(),
            levels: spec.levels,
            held: spec.held,
            tooltip_key: spec.tooltip_key,
            tooltip: spec.tooltip,
            colors: spec.colors,
            target: spec.target,
            style: spec.style,
            editor: spec.editor,
        }
    }

    fn sync_with_lazy_tooltip(
        &mut self,
        levels: [f32; 2],
        held: [f32; 2],
        tooltip_key: TooltipKey,
        format_tooltip: impl FnOnce() -> gpui::SharedString,
        theme_spec: MeterThemeSpec,
    ) -> bool {
        let same_tooltip_key = self.tooltip_key == tooltip_key;
        let same_visual = self.levels[0].to_bits() == levels[0].to_bits()
            && self.levels[1].to_bits() == levels[1].to_bits()
            && self.held[0].to_bits() == held[0].to_bits()
            && self.held[1].to_bits() == held[1].to_bits()
            && self.colors == theme_spec.colors
            && hex_widgets::MeterTargetSpec::same_bits(self.target, theme_spec.target)
            && self.style == theme_spec.style;
        if same_tooltip_key && same_visual {
            return false;
        }
        let mut changed = !same_visual;
        if !same_tooltip_key {
            let next_tooltip = format_tooltip();
            self.tooltip_key = tooltip_key;
            if self.tooltip != next_tooltip {
                self.tooltip = next_tooltip;
                changed = true;
            }
        }
        self.levels = levels;
        self.held = held;
        self.colors = theme_spec.colors;
        self.target = theme_spec.target;
        self.style = theme_spec.style;
        changed
    }

    fn sync_target(&mut self, target: Option<hex_widgets::MeterTargetSpec>) -> bool {
        if hex_widgets::MeterTargetSpec::same_bits(self.target, target) {
            return false;
        }
        self.target = target;
        true
    }
}

impl gpui::Render for DeviceMeterView {
    fn render(&mut self, _: &mut gpui::Window, _: &mut Context<Self>) -> impl IntoElement {
        let id = self.device;
        let editor = self.editor.clone();
        div()
            .id(self.hover_id.clone())
            .on_hover(move |hovered: &bool, _, cx| {
                let hovered = *hovered;
                let _ = editor.update(cx, |view, cx| {
                    let changed = view.surfaces.device_panel.update(cx, |surface, cx| {
                        let changed = if hovered {
                            surface.state.hovered_meter.replace(id) != Some(id)
                        } else if surface.state.hovered_meter == Some(id) {
                            surface.state.hovered_meter = None;
                            true
                        } else {
                            false
                        };
                        if changed {
                            cx.notify();
                        }
                        changed
                    });
                    if changed {
                        cx.notify();
                    }
                });
            })
            .flex_1()
            .h_full()
            .min_h_0()
            .child(hex_widgets::stereo_peak_meter_with_inspector(
                self.meter_id.clone(),
                hex_widgets::StereoPeakMeter {
                    levels: self.levels,
                    held: self.held,
                    tooltip: self.tooltip.clone(),
                    colors: self.colors,
                    target: self.target,
                },
                self.style,
                (!self.inline).then(|| self.scope.clone().into()),
            ))
    }
}

/// Refresh all mounted device meters' isolated entities directly on tick instead
/// of forcing a 60 Hz full-window `EditorView::render`. Returns `true` only if
/// a hovered decaying meter has no isolated entity mounted yet.
pub(in crate::editor) fn tick_hovered_isolated(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
) -> bool {
    if !view.audio_detail.clip_view_open || !view.device_panel.active {
        return false;
    }
    let hovered_needs_root = tick_hovered(view, cx)
        && view
            .surfaces
            .device_panel
            .read(cx)
            .state
            .hovered_meter
            .is_some_and(|id| !view.device_panel.meter_views.contains_key(&id));
    if view.device_panel.meter_views.is_empty() {
        return hovered_needs_root;
    }
    let playing = view.audio_status().is_some_and(|status| {
        status.playing.load(std::sync::atomic::Ordering::Relaxed)
            && !status
                .render_fault
                .load(std::sync::atomic::Ordering::Relaxed)
            && !status
                .device_fault
                .load(std::sync::atomic::Ordering::Relaxed)
            && !status
                .shutdown_complete
                .load(std::sync::atomic::Ordering::Acquire)
    });
    let any_active_or_decaying = playing
        || view.device_panel.meter_views.iter().any(|(id, meter)| {
            view.device_panel.meter_states.get(id).is_some_and(|state| {
                state.input_level > 0.0
                    || state.levels[0] > 0.0
                    || state.levels[1] > 0.0
                    || state.is_decaying()
                    || meter.read(cx).scope.read(cx).running()
            })
        });
    if !any_active_or_decaying {
        return hovered_needs_root;
    }
    let mut mounted = std::mem::take(&mut view.device_panel.meter_tick_scratch);
    mounted.clear();
    mounted.extend(
        view.device_panel
            .meter_views
            .iter()
            .map(|(&id, entity)| (id, entity.clone())),
    );
    let active_theme = theme::ActiveTheme::get(cx);
    let colors = theme::meter_colors(active_theme);
    let style = theme::control_style(active_theme);
    let target = theme::meter_target_spec(active_theme, style.rail, view.active_target_gain_db());
    let theme_spec = MeterThemeSpec {
        colors,
        target,
        style,
    };
    let mut any_changed = false;
    for &(id, ref entity) in &mounted {
        let Some(meta) = view
            .state
            .as_ref()
            .and_then(|state| state.project.device(id))
            .map(DeviceMeterMeta::from_device)
        else {
            continue;
        };
        let scope = entity.read(cx).scope.clone();
        let (levels, held, tooltip_peaks) = sample_levels(view, meta.id, meta.type_id, &scope, cx);
        let tooltip_key =
            TooltipKey::new(tooltip_peaks, held, meta.input_gain_db, meta.output_gain_db);
        let changed = entity.update(cx, |meter, cx| {
            let changed = meter.sync_with_lazy_tooltip(
                levels,
                held,
                tooltip_key,
                || {
                    theme::text(tooltip_text(
                        tooltip_peaks,
                        held,
                        meta.input_gain_db,
                        meta.output_gain_db,
                    ))
                },
                theme_spec,
            );
            if changed {
                cx.notify();
            }
            changed
        });
        any_changed |= changed;
    }
    mounted.clear();
    view.device_panel.meter_tick_scratch = mounted;
    if any_changed {
        view.audio_pub.playback_subviews.mark_tick_activity();
    }
    hovered_needs_root
}

fn sample_levels(
    view: &mut EditorView,
    id: DeviceId,
    type_id: hex_lattice_contract::DeviceTypeId,
    scope: &Entity<scope::Scope>,
    cx: &mut Context<EditorView>,
) -> ([f32; 2], [f32; 2], [f32; 2]) {
    // Follow the audible device through pending edits; never read a candidate or export.
    let source = audible_meter(view, id, type_id);
    let status = view.audio_status();
    let healthy = status.is_some_and(|status| {
        !status
            .render_fault
            .load(std::sync::atomic::Ordering::Relaxed)
            && !status
                .device_fault
                .load(std::sync::atomic::Ordering::Relaxed)
            && !status.shutdown_complete.load(Acquire)
    });
    let playing = healthy
        && status.is_some_and(|status| status.playing.load(std::sync::atomic::Ordering::Relaxed));
    // Borrow only while reading peaks: caching an individual endpoint would outlive the
    // charged observation that owns it, especially when this panel is no longer visible.
    let has_source = source.is_some() || preserves_handoff_source(view, id, type_id);
    let peaks = source.map_or_else(Default::default, hex_engine::DeviceMeter::take_peaks);
    if type_id == hex_devices::multiband_dynamics::MULTIBAND_DYNAMICS_TYPE_ID {
        let bands = source
            .map(|meter| {
                meter
                    .take_multiband()
                    .map(|band| (band.level, band.gain_db))
            })
            .unwrap_or_default();
        if let Some(display) = scope.read(cx).bands.clone() {
            display.update(cx, |display, cx| {
                if display.record(Instant::now(), playing && has_source, bands) {
                    cx.notify();
                }
            });
        }
    }
    if type_id == hex_devices::bond::TYPE_ID {
        let dynamics = source.map_or_else(Default::default, hex_engine::DeviceMeter::take_dynamics);
        if let Some(display) = scope.read(cx).bond.clone() {
            display.update(cx, |meter, cx| {
                if meter.record(
                    Instant::now(),
                    playing && has_source,
                    dynamics,
                    peaks.output,
                ) {
                    cx.notify();
                }
            });
        }
    }
    let scope_input = if type_id == hex_devices::drum_bus::TYPE_ID {
        source.map_or(0., |meter| meter.take_dynamics().post_input_peak)
    } else {
        peaks.input
    };
    let state = view.device_panel.meter_states.entry(id).or_default();
    state.attach(type_id, has_source);
    let now = Instant::now();
    let elapsed = now.saturating_duration_since(state.updated).as_secs_f32();
    state.updated = now;
    scope.update(cx, |scope, cx| {
        if scope.record(
            now,
            type_id,
            has_source && healthy,
            playing,
            scope_input,
            peaks.output,
        ) {
            cx.notify();
        }
    });
    state.record_input(peaks.input, playing, elapsed);
    state.record(peaks.output, playing, healthy, elapsed);
    // Mirror the same drain. A second take_peaks would starve one of the views.
    if let Some(output) = view.device_panel.package_meters.get(&id) {
        output.update(cx, |meter, cx| meter.sync(type_id, state.levels, cx));
    }
    (state.levels, state.held, state.tooltip_peaks)
}

pub(super) fn bond_view(
    view: &EditorView,
    id: DeviceId,
    cx: &mut Context<EditorView>,
) -> Option<Entity<bond_panel::Meter>> {
    let scope = view
        .device_panel
        .meter_views
        .get(&id)?
        .read(cx)
        .scope
        .clone();
    Some(scope.update(cx, |scope, cx| {
        scope
            .bond
            .get_or_insert_with(|| cx.new(|_| bond_panel::Meter::default()))
            .clone()
    }))
}

/// Keep the inline band overlay independent of the output history inspector.
pub(super) fn band_view(
    view: &EditorView,
    id: DeviceId,
    states: [multiband_panel::BandState; 3],
    cx: &mut Context<EditorView>,
) -> Option<gpui::AnyView> {
    let scope = view
        .device_panel
        .meter_views
        .get(&id)?
        .read(cx)
        .scope
        .clone();
    let display = scope.update(cx, |scope, cx| {
        scope
            .bands
            .get_or_insert_with(|| cx.new(|_| multiband_panel::meters::Meters::default()))
            .clone()
    });
    display.update(cx, |display, cx| {
        if display.set_states(states) {
            cx.notify();
        }
    });
    Some(display.into())
}

pub(super) fn scope_view(view: &EditorView, id: DeviceId, cx: &App) -> Option<gpui::AnyView> {
    Some(
        view.device_panel
            .meter_views
            .get(&id)?
            .read(cx)
            .scope
            .clone()
            .into(),
    )
}

/// Push the active project target gain into all mounted device meters immediately,
/// including while playback is stopped.
pub(super) fn sync_target_gain(view: &EditorView, cx: &mut Context<EditorView>) {
    if view.device_panel.meter_views.is_empty() {
        return;
    }
    let active_theme = theme::ActiveTheme::get(cx);
    let style = theme::control_style(active_theme);
    let target = theme::meter_target_spec(active_theme, style.rail, view.active_target_gain_db());
    for entity in view.device_panel.meter_views.values() {
        entity.update(cx, |meter, cx| {
            if meter.sync_target(target) {
                cx.notify();
            }
        });
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
pub(super) fn meter_levels_for_test(
    view: &EditorView,
    device: DeviceId,
) -> Option<([f32; 2], [f32; 2])> {
    view.device_panel
        .meter_states
        .get(&device)
        .map(|state| (state.levels, state.held))
}

/// Post-device stereo meter between devices: left/right output peaks.
/// The hover tooltip updates live with a slow-decaying output peak alongside
/// the latched held peak. Host trim stays canonical device state edited by
/// automation; a non-neutral trim is disclosed in the tooltip rather than
/// hidden. A click clears the held peaks (Pulse #3273) and decaying readout and
/// also reaches the device frame's selection listener; it never edits the
/// project. Insertion after this device uses the sibling hover-reveal `+` bar
/// placed immediately to the right of the meter strip.
pub(super) fn render(
    view: &mut EditorView,
    device: &hex_project::Device,
    cx: &mut Context<EditorView>,
    inline: bool,
) -> Stateful<Div> {
    let meta = DeviceMeterMeta::from_device(device);
    let scope = view
        .device_panel
        .meter_views
        .get(&meta.id)
        .map(|meter| meter.read(cx).scope.clone())
        .unwrap_or_else(|| cx.new(|_| scope::Scope::new(meta.id.value())));
    let (levels, held, tooltip_peaks) = sample_levels(view, meta.id, meta.type_id, &scope, cx);
    let tooltip_key = TooltipKey::new(tooltip_peaks, held, meta.input_gain_db, meta.output_gain_db);
    let active_theme = theme::ActiveTheme::get(cx);
    let colors = theme::meter_colors(active_theme);
    let style = theme::control_style(active_theme);
    let target = theme::meter_target_spec(active_theme, style.rail, view.active_target_gain_db());
    let id = meta.id;
    let weak_editor = cx.entity().downgrade();
    let meter_entity = view
        .device_panel
        .meter_views
        .entry(id)
        .or_insert_with(|| {
            let tooltip = theme::text(tooltip_text(
                tooltip_peaks,
                held,
                meta.input_gain_db,
                meta.output_gain_db,
            ));
            cx.new(|_| {
                DeviceMeterView::new(DeviceMeterSpec {
                    scope,
                    inline,
                    device: id,
                    levels,
                    held,
                    tooltip_key,
                    tooltip,
                    colors,
                    target,
                    style,
                    editor: weak_editor,
                })
            })
        })
        .clone();
    meter_entity.update(cx, |meter, cx| {
        let changed = meter.inline != inline;
        meter.inline = inline;
        if meter.sync_with_lazy_tooltip(
            levels,
            held,
            tooltip_key,
            || {
                theme::text(tooltip_text(
                    tooltip_peaks,
                    held,
                    meta.input_gain_db,
                    meta.output_gain_db,
                ))
            },
            MeterThemeSpec {
                colors,
                target,
                style,
            },
        ) || changed
        {
            cx.notify();
        }
    });
    let nested_controls = nested::end_slot_controls(view, device, cx);
    div()
        .id(ElementId::Name(
            format!("device-{}-output-meter-strip", id.value()).into(),
        ))
        .debug_selector(move || format!("device-{}-output-meter-strip", id.value()))
        .on_mouse_down(
            gpui::MouseButton::Right,
            cx.listener(|view, event: &gpui::MouseDownEvent, window, cx| {
                view.open_target_gain_menu(event.position, window, cx);
                cx.stop_propagation();
            }),
        )
        .on_click(cx.listener(move |view, _: &gpui::ClickEvent, _, cx| {
            if view
                .device_panel
                .meter_states
                .get_mut(&id)
                .is_some_and(MeterState::acknowledge)
            {
                cx.notify();
            }
        }))
        .w(px(WIDTH))
        .h_full()
        .flex()
        .flex_shrink_0()
        .flex_col()
        .items_center()
        .gap(px(2.0))
        .py(px(4.0))
        .children(nested_controls)
        .child(
            div()
                .flex_1()
                .w_full()
                .min_h_0()
                .child(view.device_overlay_slot_or_inline(meter_entity)),
        )
}
