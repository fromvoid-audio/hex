//! Bounded fixed-band parameter plans. One keyed host snapshot owns all values,
//! refusal, terminal paint and history; this module owns only pointer origins.
use super::*;
use hex_lattice_contract::DeviceParameterSnapshot;
use hex_session::device_gesture::GestureKey;
use hex_widgets::ResponseGraphPhase as Phase;

#[derive(Clone, Copy)]
struct Origin {
    first: ParameterId,
    second: ParameterId,
    frequency: f32,
    vertical: f32,
    x: f32,
    y: f32,
    q: bool,
}
pub(in crate::editor::device_panel) struct Drag {
    key: GestureKey,
    pub(in crate::editor::device_panel) node: u32,
    origin: [f32; 2],
    rate: u32,
    bands: Vec<Origin>,
    axes: (ParameterId, ParameterId),
    touch: super::super::eq_automation::DragTouch,
}

fn bank(view: &mut EditorView, device: DeviceId, metadata: &NativeDeviceView) -> usize {
    let mode = value(view, device, metadata, id(201))
        .and_then(choice)
        .unwrap_or(0)
        .min(2);
    let lane = view
        .device_panel
        .eq8_panels
        .get(&device)
        .map_or(0, |p| p.selected_lane)
        .min(if mode == 0 { 0 } else { 1 });
    match mode {
        1 => 1 + lane,
        2 => 3 + lane,
        _ => 0,
    }
}
fn metadata(view: &EditorView, device: DeviceId) -> Option<NativeDeviceView> {
    view.device_panel
        .views
        .get(&device)
        .and_then(|(_, _, v)| v.as_ref().ok())
        .cloned()
}
fn snapshot(
    bands: &[Origin],
    delta: [f32; 2],
    rate: u32,
) -> Result<DeviceParameterSnapshot, &'static str> {
    if bands.is_empty() || bands.len() > BAND_COUNT || delta.iter().any(|v| !v.is_finite()) {
        return Err("eq8 group geometry unavailable");
    }
    let mut low = [-1.0f32; 2];
    let mut high = [1.0f32; 2];
    for b in bands {
        for (axis, position) in [b.x, b.y].into_iter().enumerate() {
            if !position.is_finite() || !(0.0..=1.0).contains(&position) {
                return Err("eq8 group geometry unavailable");
            }
            low[axis] = low[axis].max(-position);
            high[axis] = high[axis].min(1.0 - position);
        }
    }
    let delta = [
        delta[0].clamp(low[0], high[0]),
        delta[1].clamp(low[1], high[1]),
    ];
    let mut entries = Vec::with_capacity(bands.len() * 2);
    for b in bands {
        entries.push((
            b.first,
            ParameterValue::Float(if delta[0] == 0.0 {
                b.frequency
            } else {
                graph::frequency_from_x(b.x + delta[0], rate)
            }),
        ));
        entries.push((
            b.second,
            ParameterValue::Float(if delta[1] == 0.0 {
                b.vertical
            } else if b.q {
                graph::q_from_y(b.y + delta[1])
            } else {
                graph::gain_from_y(b.y + delta[1])
            }),
        ));
    }
    DeviceParameterSnapshot::new(&entries).map_err(|_| "eq8 group parameters unavailable")
}

fn live_group_drag_matches(view: &EditorView, device: DeviceId, key: GestureKey) -> bool {
    !view.device_panel.gesture.has_pending_terminal()
        && view
            .device_panel
            .gesture
            .snapshot()
            .is_some_and(|snapshot| {
                snapshot.key == key
                    && snapshot.key.generation == view.project_generation
                    && snapshot.target == GestureTarget::DeviceParameterSnapshot { device }
            })
}

pub(in crate::editor::device_panel) fn event(
    view: &mut EditorView,
    device: DeviceId,
    mask: u8,
    event: ResponseGraphEvent,
    cx: &Context<EditorView>,
) {
    if event.phase == Phase::Begin {
        // Never wipe an active, non-terminal group drag on a nested Begin.
        if let Some(active_key) = view
            .device_panel
            .eq8_graphs
            .get(&device)
            .and_then(|control| control.group_drag.as_ref().map(|drag| drag.key))
            && live_group_drag_matches(view, device, active_key)
        {
            return;
        }
        if let Some(control) = view.device_panel.eq8_graphs.get_mut(&device) {
            control.group_drag = None;
        }
        if view.device_panel.gesture.snapshot().is_some() {
            view.device_panel.message = Some("wait for the current device edit, then retry".into());
            return;
        }
        let Some(metadata) = metadata(view, device) else {
            return;
        };
        let bank = bank(view, device, &metadata);
        let rate = view
            .state
            .as_ref()
            .map_or(48_000, |s| s.project.sample_rate());
        let upper = (rate as f32 * 0.49).min(MAX_HZ);
        let mut axes = None;
        let mut bands = Vec::with_capacity(BAND_COUNT);
        for band in 0..BAND_COUNT {
            if mask & (1 << band) == 0 {
                continue;
            }
            let command_q = event.modifiers.secondary()
                && !event.modifiers.alt
                && (!cfg!(target_os = "macos") || !event.modifiers.control);
            let q = graph::value(view, device, &metadata, band_id(bank, band, 1))
                .and_then(choice)
                .is_some_and(|k| k >= 3)
                || command_q;
            let first = band_id(bank, band, 2);
            let second = band_id(bank, band, if q { 4 } else { 3 });
            let Some(frequency) = value(view, device, &metadata, first).and_then(graph::float)
            else {
                return;
            };
            let Some(vertical) = value(view, device, &metadata, second).and_then(graph::float)
            else {
                return;
            };
            if band == event.node_id as usize {
                axes = Some((first, second));
            }
            bands.push(Origin {
                first,
                second,
                frequency,
                vertical,
                x: graph::log_position(frequency, MIN_HZ, upper),
                y: if q {
                    graph::log_position(vertical, MIN_Q, MAX_Q)
                } else {
                    (vertical - MIN_GAIN_DB) / (MAX_GAIN_DB - MIN_GAIN_DB)
                },
                q,
            });
        }
        let Some(axes) = axes else {
            return;
        };
        match snapshot(&bands, [0.0, 0.0], rate)
            .and_then(|initial| view.begin_device_snapshot_gesture(device, initial))
        {
            Ok(key) => {
                if let Some(control) = view.device_panel.eq8_graphs.get_mut(&device) {
                    control.group_drag = Some(Drag {
                        key,
                        node: event.node_id,
                        origin: event.position,
                        rate,
                        bands,
                        axes,
                        touch: super::super::eq_automation::DragTouch::new(
                            event.position,
                            control.entity.read(cx).plot_bounds(),
                        ),
                    });
                }
            }
            Err(error) => view.device_panel.message = Some(error.into()),
        }
        return;
    }
    let Some((plan_key, plan_node)) = view
        .device_panel
        .eq8_graphs
        .get(&device)
        .and_then(|c| c.group_drag.as_ref().map(|plan| (plan.key, plan.node)))
    else {
        return;
    };
    if !live_group_drag_matches(view, device, plan_key) {
        if let Some(control) = view.device_panel.eq8_graphs.get_mut(&device) {
            control.group_drag = None;
        }
        return;
    }
    if event.node_id != plan_node {
        return;
    }
    let Some(mut plan) = view
        .device_panel
        .eq8_graphs
        .get_mut(&device)
        .and_then(|c| c.group_drag.take())
    else {
        return;
    };
    let delta = [
        event.position[0] - plan.origin[0],
        event.position[1] - plan.origin[1],
    ];
    let result = match event.phase {
        Phase::Cancel => view.cancel_device_gesture(),
        Phase::Commit => snapshot(&plan.bands, delta, plan.rate)
            .and_then(|values| view.device_panel.gesture.finish_snapshot(values))
            .map(|()| {
                view.pump_device_gesture();
            }),
        Phase::Change => snapshot(&plan.bands, delta, plan.rate)
            .and_then(|values| {
                view.device_panel
                    .gesture
                    .change_snapshot(values)
                    .map(|_| ())
            })
            .map(|()| {
                view.pump_device_gesture();
            }),
        _ => Ok(()),
    };
    if let Err(error) = result {
        view.device_panel.message = Some(error.into());
    } else if matches!(event.phase, Phase::Change | Phase::Commit)
        && let Some(target) = plan
            .touch
            .moved(event.position, Some(plan.axes.0), plan.axes.1)
    {
        view.remember_automation_parameter(device, target);
    }
    if event.phase == Phase::Change
        && let Some(control) = view.device_panel.eq8_graphs.get_mut(&device)
    {
        control.group_drag = Some(plan);
    }
}

pub(super) fn disable(view: &mut EditorView, device: DeviceId, cx: &mut Context<EditorView>) {
    set_selected_enabled(view, device, Some(false), cx);
}

/// Toggles band enable uniformly on the EQ8 panel's selected band(s) in one
/// atomic parameter-snapshot gesture, returning `true` when consumed.
pub(in crate::editor::device_panel) fn toggle_selected_bands_enabled(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    apply: bool,
) -> bool {
    let mask = view
        .device_panel
        .eq8_panels
        .get(&device)
        .map_or(0, selection::mask);
    if mask == 0 {
        return false;
    }
    if apply {
        set_selected_enabled(view, device, None, cx);
    }
    true
}

fn set_selected_enabled(
    view: &mut EditorView,
    device: DeviceId,
    target_enabled: Option<bool>,
    cx: &mut Context<EditorView>,
) {
    if view.selection_delete_blocked() || !finalize_controls(view, cx) {
        return;
    }
    let mask = view
        .device_panel
        .eq8_panels
        .get(&device)
        .map_or(0, selection::mask);
    if mask == 0 {
        return;
    }
    let Some(metadata) = metadata(view, device) else {
        return;
    };
    let bank = bank(view, device, &metadata);
    let mut initial = Vec::with_capacity(BAND_COUNT);
    for band in 0..BAND_COUNT {
        if mask & (1 << band) == 0 {
            continue;
        }
        let id = band_id(bank, band, 0);
        let Some(current) = value(view, device, &metadata, id) else {
            return;
        };
        initial.push((id, current));
    }
    let next_enabled = target_enabled.unwrap_or_else(|| {
        !initial
            .iter()
            .any(|(_, current)| *current == ParameterValue::Bool(true))
    });
    let updated: Vec<_> = initial
        .iter()
        .map(|&(id, _)| (id, ParameterValue::Bool(next_enabled)))
        .collect();
    let result = DeviceParameterSnapshot::new(&initial)
        .map_err(|_| "eq8 group parameters unavailable")
        .and_then(|initial| {
            let updated = DeviceParameterSnapshot::new(&updated)
                .map_err(|_| "eq8 group parameters unavailable")?;
            view.begin_device_snapshot_gesture(device, initial)?;
            let result = view.device_panel.gesture.finish_snapshot(updated);
            if result.is_err() {
                let _ = view.cancel_device_gesture();
            } else {
                view.pump_device_gesture();
            }
            result
        });
    if let Err(error) = result {
        view.device_panel.message = Some(error.into());
    }
    cx.notify();
}

#[cfg(all(test, not(feature = "ui-test-support")))]
mod tests {
    use super::*;
    #[test]
    fn group_snapshot_keeps_exact_origins_and_common_bounded_delta() {
        let origins = [
            Origin {
                first: id(3),
                second: id(4),
                frequency: 100.0,
                vertical: 0.0,
                x: 0.2,
                y: 0.5,
                q: false,
            },
            Origin {
                first: id(8),
                second: id(9),
                frequency: 1000.0,
                vertical: 0.0,
                x: 0.8,
                y: 0.5,
                q: false,
            },
        ];
        let exact = snapshot(&origins, [0.0, 0.0], 48_000).unwrap();
        assert_eq!(exact.entries()[0].1, ParameterValue::Float(100.0));
        assert_eq!(exact.entries()[2].1, ParameterValue::Float(1000.0));
        let bounded = snapshot(&origins, [1.0, 0.1], 48_000).unwrap();
        let ParameterValue::Float(a) = bounded.entries()[0].1 else {
            panic!("frequency")
        };
        let ParameterValue::Float(b) = bounded.entries()[2].1 else {
            panic!("frequency")
        };
        assert!(
            (graph::log_position(b, MIN_HZ, MAX_HZ) - graph::log_position(a, MIN_HZ, MAX_HZ) - 0.6)
                .abs()
                < 1e-5
        );
        assert_eq!(bounded.entries()[1].1, bounded.entries()[3].1);
        assert!(snapshot(&origins, [f32::NAN, 0.0], 48_000).is_err());
    }
}
