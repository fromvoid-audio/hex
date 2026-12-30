//! Passive, independently repainted indicators. The display tick borrows the
//! audible endpoint only while sampling. No UI entity retains the audio graph.
use super::*;
use std::sync::atomic::Ordering::Relaxed;

mod art;
pub(in crate::editor::device_panel) use art::Histories;
pub(super) use art::{ViewSize, graphic, map_icon};

pub(in crate::editor::device_panel) struct Tick;
impl gpui::EventEmitter<Tick> for EditorView {}

#[derive(Clone, Copy)]
pub(super) enum Signal {
    Source(MappingOutput),
    Route(DeviceModulationRoute),
    Target(DeviceAutomationTarget, f32, Option<DeviceModulationRoute>),
}

impl Signal {
    pub(super) fn position(
        self,
        bank: &DeviceModulation,
        preview: Option<(ModulationRouteId, ModulationAmount)>,
        scale: Option<hex_engine::GainModulationScale>,
        mut sum: Offset,
        read: impl Fn(ModulationSourceId, ModulationOutputId) -> Option<f32>,
    ) -> Option<f32> {
        let source = |id| bank.sources().iter().find(|s| s.id == id && s.enabled);
        let contribution = |route: &DeviceModulationRoute| {
            let sample = read(route.source, route.output)?;
            Some(route_contribution(
                sample,
                &display_route(*route, preview),
                source(route.source)?,
            ))
        };
        let position = match self {
            Self::Source(key) => {
                0.5 + 0.5 * read(key.source, key.output)? * source(key.source)?.scale.get()
            }
            Self::Route(route) => 0.5 + 0.5 * contribution(&route)?,
            Self::Target(target, base, added) => {
                for route in bank.routes().iter().chain(added.iter()).filter(|r| r.enabled && matches!(
                    r.destination, ModulationDestination::Device { target: t, .. } if t == target
                )) {
                    if bank.sources().iter().any(|s| s.id == route.source && s.enabled) {
                        sum.include(route, contribution(route)?);
                    }
                }
                sum.apply(base, scale)
            }
        };
        Some(position.clamp(0.0, 1.0))
    }

    fn sample(self, view: &EditorView, device: DeviceId) -> Option<f32> {
        if let Self::Source(key) = self {
            let bank = view.state.as_ref()?.project.device(device)?.modulation();
            let read = source_reader(view, device, key.source)?;
            return self.position(bank, None, None, Offset::default(), |_, output| {
                Some(read(output)?.sample)
            });
        }
        self.sample_with(view, device, &[], None)
    }

    fn sample_with(
        self,
        view: &EditorView,
        device: DeviceId,
        external: &[(DeviceId, DeviceModulationRoute)],
        scale: Option<hex_engine::GainModulationScale>,
    ) -> Option<f32> {
        let status = view.audio_status()?;
        if status.render_fault.load(Relaxed)
            || status.device_fault.load(Relaxed)
            || status.shutdown_complete.load(Acquire)
        {
            return None;
        }
        let current = view.state.as_ref()?.project.device(device)?;
        let audible = view
            .audio_pub
            .audible_playback
            .as_ref()?
            .state
            .project
            .device(device)?;
        if audible.bypassed() || current.modulation() != audible.modulation() {
            return None;
        }
        let meter = device_meter::audible_meter(view, device, current.state().type_id())?;
        self.position(
            current.modulation(),
            target_drag::preview(view, device),
            scale,
            external_contribution(view, external)?,
            |id, output| meter.modulation_sample(id, output),
        )
    }
}

/// Read both kinds of routing from the same audible project as the target.
/// A bypass, replacement, or pending edit must not reuse an old cursor.
fn source_reader(
    view: &EditorView,
    device: DeviceId,
    source: ModulationSourceId,
) -> Option<impl Fn(ModulationOutputId) -> Option<hex_engine::ModulationReading> + '_> {
    let status = view.audio_status()?;
    if status.render_fault.load(Relaxed)
        || status.device_fault.load(Relaxed)
        || status.shutdown_complete.load(Acquire)
    {
        return None;
    }
    let current = view.state.as_ref()?.project.device(device)?;
    let audible = view
        .audio_pub
        .audible_playback
        .as_ref()
        .filter(|candidate| candidate.project_generation == view.project_generation)?;
    let heard = audible.state.project.device(device)?;
    if current.bypassed()
        || heard.bypassed()
        || current.state().type_id() != heard.state().type_id()
        || current.modulation() != heard.modulation()
        || !current
            .modulation()
            .sources()
            .iter()
            .any(|s| s.id == source && s.enabled)
    {
        return None;
    }
    let local = device_meter::audible_meter(view, device, current.state().type_id());
    Some(move |output| {
        let key = MappingOutput { source, output };
        // Project-wide routes have their own source bank (also for hosted devices).
        if current.modulation().routes().iter().any(|r| {
            r.enabled
                && key.owns(r)
                && matches!(
                    r.destination,
                    ModulationDestination::PeerDevice { .. } | ModulationDestination::Mixer(_)
                )
        }) {
            let meter = match &audible.observation {
                Some(observation) => observation.daw_modulation()?,
                None => audible
                    .prepared_revision
                    .as_ref()?
                    .arrangement()
                    .daw_modulation()?
                    .meter(),
            };
            return meter.reading(key.source, key.output);
        }
        local?.modulation_reading(source, output)
    })
}

/// Routes that reach a target from outside its own device, with their owners.
pub(super) type ExternalRoutes = Vec<(DeviceId, DeviceModulationRoute)>;

/// What `routes` add to their target right now. The engine runs these in its
/// own project-wide program, so read the samples it applied, not a device's.
fn external_contribution(
    view: &EditorView,
    routes: &[(DeviceId, DeviceModulationRoute)],
) -> Option<Offset> {
    if routes.is_empty() {
        return Some(Offset::default());
    }
    let status = view.audio_status()?;
    if !status.playing.load(Acquire)
        || status.render_fault.load(Relaxed)
        || status.device_fault.load(Relaxed)
        || status.shutdown_complete.load(Acquire)
    {
        return None;
    }
    let audible = view
        .audio_pub
        .audible_playback
        .as_ref()
        .filter(|candidate| candidate.project_generation == view.project_generation)?;
    let meter = match &audible.observation {
        Some(observation) => observation.daw_modulation()?,
        None => {
            let revision = audible.prepared_revision.as_ref()?;
            revision.arrangement().daw_modulation()?.meter()
        }
    };
    let project = &view.state.as_ref()?.project;
    let mut sum = Offset::default();
    for (owner, route) in routes {
        let heard = audible.state.project.device(*owner)?.modulation();
        if project.device(*owner)?.modulation() != heard {
            return None;
        }
        let sample = meter.sample(route.source, route.output)?;
        let route = display_route(*route, target_drag::preview(view, *owner));
        let source = heard
            .sources()
            .iter()
            .find(|s| s.id == route.source && s.enabled)?;
        sum.include(&route, route_contribution(sample, &route, source));
    }
    Some(sum)
}

/// A device state as modulation currently shapes it, for displays that draw a
/// whole device instead of one control.
pub(in crate::editor::device_panel) struct ModulatedState {
    pub(in crate::editor::device_panel) state: NativeDeviceState,
    /// Every modulated parameter, with its modulator's color.
    colors: Vec<(ParameterId, u32)>,
}

impl ModulatedState {
    /// The color for something drawn from `parameters`, if any is modulated.
    pub(in crate::editor::device_panel) fn color(
        &self,
        parameters: impl IntoIterator<Item = ParameterId>,
    ) -> Option<u32> {
        parameters.into_iter().find_map(|id| {
            self.colors
                .iter()
                .find(|(modulated, _)| *modulated == id)
                .map(|(_, color)| *color)
        })
    }

    pub(in crate::editor::device_panel) fn first_color(&self) -> Option<u32> {
        self.colors.first().map(|(_, color)| *color)
    }
}

/// Add live modulation to `displayed`, the state a panel draws, which already
/// holds automation and any drag in progress. `None` when nothing is modulated
/// or no audible sample is available.
pub(in crate::editor::device_panel) fn modulated_state(
    view: &EditorView,
    device: DeviceId,
    class: NativeDeviceClass,
    displayed: &NativeDeviceState,
    theme: theme::ActiveTheme,
) -> Option<ModulatedState> {
    let (_, _, metadata) = view.device_panel.views.get(&device)?;
    let parameters = &metadata.as_ref().ok()?.parameters;
    modulated_state_with(view, device, class, parameters, displayed, theme)
}

/// [`modulated_state`] while a panel renders, when its metadata is taken out of
/// the view and passed along instead.
pub(super) fn modulated_state_with(
    view: &EditorView,
    device: DeviceId,
    class: NativeDeviceClass,
    parameters: &[NativeDeviceParameterView],
    displayed: &NativeDeviceState,
    theme: theme::ActiveTheme,
) -> Option<ModulatedState> {
    let bank = view.state.as_ref()?.project.device(device)?.modulation();
    let peers = external_routes(view, |destination| {
        matches!(
            destination,
            ModulationDestination::PeerDevice { device: peer, .. } if *peer == device
        )
    });
    if bank.is_empty() && peers.is_empty() {
        return None;
    }
    let own = bank
        .routes()
        .iter()
        .filter(|route| route.enabled)
        .filter_map(|route| {
            let source = bank
                .sources()
                .iter()
                .find(|source| source.enabled && source.id == route.source)?;
            Some((source, route.destination))
        });
    let mut state = displayed.clone();
    let mut colors: Vec<(ParameterId, u32)> = Vec::new();
    for (source, destination) in own.chain(peers.iter().map(|e| (e.source, e.route.destination))) {
        let (ModulationDestination::Device {
            target: target @ DeviceAutomationTarget::Parameter(id),
            ..
        }
        | ModulationDestination::PeerDevice {
            target: target @ DeviceAutomationTarget::Parameter(id),
            ..
        }) = destination
        else {
            continue;
        };
        if colors.iter().any(|(seen, _)| *seen == id) {
            continue;
        }
        let Some((descriptor, semantics)) = parameters
            .iter()
            .find(|row| row.descriptor.id == id)
            .and_then(|row| Some((row.descriptor, row.semantics?)))
        else {
            continue;
        };
        let law = semantics.normalization;
        let scale = hex_engine::GainModulationScale::prepare(descriptor, semantics);
        let base = hex_engine::native_device_parameter_for_class(class, displayed, id).ok()?;
        let base = law.normalize(descriptor, base).ok()?;
        let external: ExternalRoutes = peers
            .iter()
            .filter(|e| {
                matches!(
                    e.route.destination,
                    ModulationDestination::PeerDevice { target: t, .. } if t == target
                )
            })
            .map(|e| (e.owner, e.route))
            .collect();
        let position =
            Signal::Target(target, base, None).sample_with(view, device, &external, scale)?;
        let value = law.denormalize(descriptor, position).ok()?;
        state =
            hex_engine::patch_native_device_parameter_for_class(class, &state, id, value).ok()?;
        colors.push((id, theme::element_colors(theme, source.color).accent));
    }
    (!colors.is_empty()).then_some(ModulatedState { state, colors })
}

struct TargetDisplay {
    low: f32,
    high: f32,
    base: f32,
    dial: Option<(gpui::Bounds<Pixels>, DialLayout)>,
    vertical: bool,
}

impl TargetDisplay {
    fn render(&self, position: Option<f32>, color: u32, cx: &gpui::App) -> Div {
        let marker = rgb(theme::color_in(cx, theme::PaletteRole::Text));
        let base = self.base;
        let low = self.low;
        let high = self.high;
        if let Some((bounds, layout)) = self.dial {
            let size = f32::from(bounds.size.width);
            let pan = layout == DialLayout::Pan;
            let offset = match layout {
                DialLayout::Pan => 1.5,
                DialLayout::StereoWidth => size * 0.225,
                _ => 0.0,
            };
            let center = gpui::point(px(size / 2.0), px(size / 2.0 + offset));
            let radius = size / 2.0 - if pan { 1.0 } else { 3.8 };
            let polar = move |value: f32| {
                let angle = layout.angle(value);
                center + gpui::point(px(radius * angle.cos()), px(radius * angle.sin()))
            };
            return div()
                .absolute()
                .left(bounds.origin.x)
                .top(bounds.origin.y)
                .size(bounds.size.width)
                .debug_selector(|| "modulation-dial-range".into())
                .child(
                    gpui::canvas(
                        |_, _, _| (),
                        move |bounds, _, window, _| {
                            let arc = |from: f32, to: f32, width, tint, window: &mut Window| {
                                if from == to {
                                    return;
                                }
                                let mut path = gpui::PathBuilder::stroke(px(width));
                                path.move_to(bounds.origin + polar(from));
                                for i in 1..=32 {
                                    path.line_to(
                                        bounds.origin + polar(from + (to - from) * i as f32 / 32.0),
                                    );
                                }
                                if let Ok(path) = path.build() {
                                    window.paint_path(path, tint);
                                }
                            };
                            arc(
                                low,
                                high,
                                2.5,
                                gpui::Hsla::from(rgb(color)).opacity(0.55),
                                window,
                            );
                            if let Some(value) = position {
                                arc(
                                    base.clamp(low, high),
                                    value.clamp(low, high),
                                    2.5,
                                    rgb(color).into(),
                                    window,
                                );
                            }
                        },
                    )
                    .absolute()
                    .inset_0()
                    .size_full(),
                )
                .children(position.map(|v| {
                    let point = polar(v);
                    div()
                        .absolute()
                        .debug_selector(|| "modulation-live-marker".into())
                        .left(point.x - px(2.0))
                        .top(point.y - px(2.0))
                        .size(px(4.0))
                        .rounded_full()
                        .bg(marker)
                }));
        }
        let vertical = self.vertical;
        let span = |start: f32, end: f32| {
            let len = gpui::relative((end - start).abs());
            let offset = gpui::relative(start.min(end));
            if vertical {
                div().absolute().w_full().bottom(offset).h(len)
            } else {
                div().absolute().h_full().left(offset).w(len)
            }
        };
        let rail = if vertical {
            div().absolute().top_0().bottom_0().right_0().w(px(4.0))
        } else {
            div().absolute().bottom_0().left_0().right_0().h(px(4.0))
        };
        let tick = |v| {
            span(v, v)
                .when(vertical, |el| el.h(px(2.0)).mb(px(-1.0)))
                .when(!vertical, |el| el.w(px(2.0)).ml(px(-1.0)))
        };
        rail.overflow_hidden()
            .bg(rgb(theme::color_in(cx, theme::PaletteRole::Border)))
            .child(span(low, high).bg(gpui::Hsla::from(rgb(color)).opacity(0.55)))
            .child(tick(base).bg(gpui::Hsla::from(marker).opacity(0.65)))
            .when_some(position, |el, v| {
                el.child(span(base.clamp(low, high), v.clamp(low, high)).bg(rgb(color)))
                    .child(
                        tick(v)
                            .debug_selector(|| "modulation-live-marker".into())
                            .bg(marker),
                    )
            })
    }
}

struct Indicator {
    target: Option<TargetDisplay>,
    position: Option<f32>,
    color: u32,
    _tick: Subscription,
}

impl Render for Indicator {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(display) = &self.target {
            return div().relative().size_full().child(display.render(
                self.position,
                self.color,
                cx,
            ));
        }
        let rail = div().relative().size_full();
        let Some(position) = self.position else {
            return rail;
        };
        let color = self.color;
        let origin = 0.5_f32;
        rail.bg(rgb(theme::color_in(&*cx, theme::PaletteRole::Border)))
            .child(
                div()
                    .absolute()
                    .h_full()
                    .left(gpui::relative(origin.min(position)))
                    .w(gpui::relative((position - origin).abs()))
                    .bg(gpui::Hsla::from(rgb(color)).opacity(0.68)),
            )
            .child(
                div()
                    .absolute()
                    .h_full()
                    .debug_selector(|| "modulation-live-marker".into())
                    .w(px(2.0))
                    .left(gpui::relative(position))
                    .ml(px(-1.0))
                    .bg(rgb(color)),
            )
    }
}

pub(super) fn indicator(
    view: &EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    signal: Signal,
    color: u32,
) -> AnyElement {
    let sample = move |view: &EditorView| signal.sample(view, device);
    let indicator = subscribe(view, cx, sample, color, None, |value, _| value);
    div()
        .absolute()
        .bottom_0()
        .left_0()
        .right_0()
        .h(px(3.0))
        .child(indicator)
        .into_any_element()
}

pub(super) fn target_indicator(
    view: &EditorView,
    cx: &mut Context<EditorView>,
    device: DeviceId,
    signal: Signal,
    external: ExternalRoutes,
    range: Reach,
    parameter: Option<&NativeDeviceParameterView>,
) -> AnyElement {
    let Signal::Target(_, base, _) = signal else {
        return div().into_any_element();
    };
    let binding = parameter.and_then(|row| {
        let key = ParameterKey {
            device,
            parameter: row.descriptor.id,
        };
        let ParameterControl::Float { entity, .. } = view.device_panel.controls.get(&key)? else {
            return None;
        };
        Some((entity.clone(), row.descriptor, row.semantics?.normalization))
    });
    let dial = binding
        .as_ref()
        .and_then(|(entity, ..)| entity.read(cx).device_dial());
    let vertical = binding
        .as_ref()
        .is_some_and(|(entity, ..)| entity.read(cx).is_vertical());
    let scale = parameter
        .and_then(|row| hex_engine::GainModulationScale::prepare(row.descriptor, row.semantics?));
    let project = move |n: f32, cx: &gpui::App| {
        let Some((entity, descriptor, law)) = &binding else {
            return n;
        };
        let Ok(ParameterValue::Float(value)) = law.denormalize(*descriptor, n) else {
            return n;
        };
        entity
            .read(cx)
            .display_position(f64::from(value))
            .unwrap_or(n)
    };
    let display = TargetDisplay {
        low: project(range.low.apply(base, scale), cx),
        high: project(range.high.apply(base, scale), cx),
        base: project(base, cx),
        dial,
        vertical,
    };
    let sample = move |view: &EditorView| signal.sample_with(view, device, &external, scale);
    subscribe(view, cx, sample, range.color, Some(display), project)
}

/// Live movement of a mixer control that shows `value`.
pub(super) fn mixer_indicator(
    view: &EditorView,
    cx: &mut Context<EditorView>,
    target: MixerModulationTarget,
    routes: ExternalRoutes,
    range: Reach,
    control: &Entity<hex_widgets::NumericControl>,
    value: f32,
) -> AnyElement {
    let base = hex_engine::mixer_modulation_position(target, value);
    let dial = control.read(cx).device_dial();
    let vertical = control.read(cx).is_vertical();
    let control = control.clone();
    let project = move |position: f32, cx: &gpui::App| {
        let value = hex_engine::mixer_modulation_value(target, position);
        control
            .read(cx)
            .display_position(f64::from(value))
            .unwrap_or(position)
    };
    let display = TargetDisplay {
        low: project(range.low.apply(base, None), cx),
        high: project(range.high.apply(base, None), cx),
        base: project(base, cx),
        dial,
        vertical,
    };
    let sample =
        move |view: &EditorView| Some(external_contribution(view, &routes)?.apply(base, None));
    subscribe(view, cx, sample, range.color, Some(display), project)
}

fn subscribe(
    view: &EditorView,
    cx: &mut Context<EditorView>,
    sample: impl Fn(&EditorView) -> Option<f32> + 'static,
    color: u32,
    target: Option<TargetDisplay>,
    project: impl Fn(f32, &gpui::App) -> f32 + 'static,
) -> AnyElement {
    let editor = cx.entity();
    let position = sample(view).map(|p| project(p, cx));
    let indicator = cx.new(|cx: &mut Context<Indicator>| Indicator {
        position,
        target,
        color,
        _tick: cx.subscribe(&editor, move |this, editor, _: &Tick, cx| {
            let next = sample(editor.read(cx)).map(|p| project(p, cx));
            if this.position != next {
                this.position = next;
                cx.notify();
            }
        }),
    });
    view.device_overlay_slot_or_inline(indicator)
}

#[cfg(all(test, feature = "ui-test-support"))]
#[path = "live_graph_tests.rs"]
mod live_graph_tests;

#[cfg(all(test, feature = "ui-test-support"))]
fn playing_utility(
    cx: &mut gpui::TestAppContext,
    kind: SourceKind,
) -> (
    crate::editor::worker_ui_fixture::WorkerUiFixture,
    DeviceId,
    ModulationSourceId,
    u64,
) {
    cx.update(crate::editor::bind_editor_keys);
    let insert = Command::from(hex_project::TrackCommand::InsertTrackWithDevice {
        name: "modulated".into(),
        before_track: None,
        slot: hex_project::TrackDeviceSlot::Effect,
        state: hex_engine::default_native_device_state(hex_devices::utility::UTILITY_TYPE_ID)
            .unwrap(),
    });
    let mut fixture =
        crate::editor::worker_ui_fixture::open_with_section_support(cx, vec![insert], false, true);
    let editor = fixture.editor.clone();
    let (track, device) = editor.read_with(cx, |view, _| {
        let track = &view.state.as_ref().unwrap().project.tracks()[0];
        (track.id(), track.devices()[0].id())
    });
    let mut edit = |cx: &mut gpui::TestAppContext, change| {
        let revision = editor.update(cx, |view, _| {
            let revision = view.state.as_ref().unwrap().revision;
            submit(view, view.project_generation, revision, device, change);
            revision
        });
        let deadline = crate::test_wait::hang_deadline();
        loop {
            fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
            if editor.update(cx, |view, cx| {
                view.tick(cx);
                assert!(view.error.is_none(), "{:?}", view.error);
                view.applied_project_revision()
                    .is_some_and(|r| r > revision)
            }) {
                break;
            }
            assert!(std::time::Instant::now() < deadline);
        }
    };
    edit(cx, Edit::Add(SourceChoice::builtin(kind)));
    let source = editor.read_with(cx, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .device(device)
            .unwrap()
            .modulation()
            .sources()[0]
            .id
    });
    edit(
        cx,
        Edit::Map(
            MappingOutput::main(source),
            MappingTarget::Device(hex_devices::utility::parameter::GAIN),
            // Stay inside the upper taper on both sides of unity (±8.4 dB).
            0.1,
        ),
    );
    let revision = editor.update(cx, |view, cx| {
        view.selected_track = Some(track);
        view.device_panel.active = true;
        view.audio_detail.clip_view_open = true;
        view.toggle_play();
        cx.notify();
        view.state.as_ref().unwrap().revision
    });
    let deadline = crate::test_wait::hang_deadline();
    while !fixture.backend.status().unwrap().playing.load(Acquire) {
        fixture.backend.render(&mut [[0.0; 2]; 64]).unwrap();
        editor.update(cx, |view, cx| {
            view.tick(cx);
        });
        assert!(std::time::Instant::now() < deadline);
    }
    (fixture, device, source, revision)
}

#[cfg(all(test, feature = "ui-test-support"))]
#[gpui::test]
fn measured_modulation_history_only_advances_with_playback(cx: &mut gpui::TestAppContext) {
    let (mut fixture, _, source, revision) = playing_utility(cx, SourceKind::Random);
    let editor = fixture.editor.clone();
    let mut visual = gpui::VisualTestContext::from_window(fixture.handle, cx);
    visual.run_until_parked();
    let toggle = visual
        .debug_bounds("device-modulator-toggle")
        .unwrap()
        .center();
    visual.simulate_click(toggle, Default::default());
    visual.run_until_parked();
    let slot = visual
        .debug_bounds(format!("host-slot-action-mod-{}", source.value()).leak())
        .unwrap();
    visual.simulate_click(slot.center(), Default::default());
    visual.run_until_parked();
    let widths = |visual: &mut gpui::VisualTestContext| {
        editor.update(visual, |view, cx| {
            super::super::tick_hovered_meter_isolated(view, cx)
        });
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear());
        ["modulation-slot-history", "modulation-detail-history"].map(|key| {
            visual
                .debug_bounds(key)
                .unwrap_or_else(|| panic!("missing {key}"))
                .size
                .width
        })
    };
    for _ in 0..4 {
        fixture.backend.render(&mut [[0.0; 2]; 512]).unwrap();
        editor.update(&mut visual, |view, cx| {
            super::super::tick_hovered_meter_isolated(view, cx)
        });
    }
    let initial = widths(&mut visual);
    assert_eq!(widths(&mut visual), initial, "a repaint inserted a sample");
    for _ in 0..8 {
        fixture.backend.render(&mut [[0.0; 2]; 512]).unwrap();
        editor.update(&mut visual, |view, cx| {
            super::super::tick_hovered_meter_isolated(view, cx)
        });
    }
    let moved = widths(&mut visual);
    assert!(
        moved[0] > initial[0] && moved[1] > initial[1],
        "{initial:?} to {moved:?}"
    );
    editor.read_with(cx, |v, _| {
        assert_eq!(v.state.as_ref().unwrap().revision, revision);
        assert!(v.device_panel.mapping_source.is_none());
        assert!(!v.edit_pending());
    });
    fixture.finish(cx);
}

#[cfg(all(test, feature = "ui-test-support"))]
#[gpui::test]
fn modulation_panel_live_lfo_moves_gain_without_edits(cx: &mut gpui::TestAppContext) {
    let (mut fixture, device, source, revision) = playing_utility(cx, SourceKind::Lfo);
    let editor = fixture.editor.clone();
    let mut visual = gpui::VisualTestContext::from_window(fixture.handle, cx);
    visual.run_until_parked();
    let position = |visual: &mut gpui::VisualTestContext| {
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear());
        let marker = visual
            .debug_bounds("modulation-live-marker")
            .expect("mapped gain indicator")
            .center();
        let dial = visual
            .debug_bounds("modulation-dial-range")
            .expect("gain range");
        assert!(dial.contains(&marker));
        marker
    };
    let mut marker = || {
        for _ in 0..4 {
            fixture.backend.render(&mut [[0.0; 2]; 512]).unwrap();
        }
        editor.update(&mut visual, |view, cx| {
            assert_eq!(view.state.as_ref().unwrap().revision, revision);
            super::super::tick_hovered_meter_isolated(view, cx);
        });
        position(&mut visual)
    };
    let before = marker();
    assert_ne!(before, marker());
    // Hold the audio sample fixed to isolate the effect of scaling from LFO motion.
    let route = editor.read_with(cx, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .device(device)
            .unwrap()
            .modulation()
            .routes()[0]
            .id
    });
    let modifiers = gpui::Modifiers::default();
    editor.update(cx, |view, cx| {
        view.device_panel.mapping_source = Some((device, MappingOutput::main(source)));
        cx.notify();
    });
    let mapped = position(&mut visual);
    // Every reachable control is outlined; only the affected one is marked.
    let mut shown = |kind: &str, parameter: ParameterId, suffix: &str| {
        let selector = format!(
            "map-{kind}-{}-{}{suffix}",
            device.value(),
            parameter.value()
        );
        visual
            .debug_bounds(Box::leak(selector.into_boxed_str()))
            .is_some()
    };
    use hex_devices::utility::parameter::{BALANCE, GAIN};
    assert!(shown("target", BALANCE, "") && shown("target", GAIN, ""));
    assert!(shown("depth", GAIN, "-affected"));
    assert!(!shown("depth", BALANCE, "-affected"));
    let target = visual
        .debug_bounds(Box::leak(
            format!(
                "map-target-{}-{}",
                device.value(),
                hex_devices::utility::parameter::GAIN.value()
            )
            .into_boxed_str(),
        ))
        .unwrap()
        .center();
    let down = gpui::point(target.x, target.y + px(10.0));
    visual.simulate_mouse_down(target, MouseButton::Left, modifiers);
    visual.simulate_mouse_move(down, Some(MouseButton::Left), modifiers);
    let neutral = position(&mut visual);
    assert_ne!(mapped, neutral);
    // Reverse the same depth with the sample frozen. Equal angular distances
    // on a circle have equal chords, allowing for GPUI pixel rounding.
    let reversed = gpui::point(target.x, target.y + px(20.0));
    visual.simulate_mouse_move(reversed, Some(MouseButton::Left), modifiers);
    let distance =
        |p: gpui::Point<Pixels>| f32::from(p.x - neutral.x).hypot(f32::from(p.y - neutral.y));
    let opposite = position(&mut visual);
    assert_ne!(mapped, opposite);
    assert!((distance(mapped) - distance(opposite)).abs() < 1.5);
    visual.simulate_keystrokes("escape");
    visual.simulate_mouse_up(down, MouseButton::Left, modifiers);
    assert_eq!(mapped, position(&mut visual));
    editor.update(cx, |view, cx| {
        view.device_panel.mapping_source = None;
        cx.notify();
    });
    visual.run_until_parked();
    let toggle = visual
        .debug_bounds("device-modulator-toggle")
        .unwrap()
        .center();
    visual.simulate_click(toggle, modifiers);
    visual.run_until_parked();
    let slot = visual
        .debug_bounds(Box::leak(
            format!("host-slot-action-mod-{}", source.value()).into_boxed_str(),
        ))
        .unwrap();
    // The slot and its map button follow committed audio even before selection.
    let slot_frame = |visual: &mut gpui::VisualTestContext| {
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear());
        let dot = visual
            .debug_bounds("modulation-slot-playhead")
            .expect("slot cursor")
            .center();
        let pulse = visual
            .debug_bounds("modulation-slot-pulse")
            .expect("live map icon");
        (dot, pulse.size.width)
    };
    let before = slot_frame(&mut visual);
    editor.update(&mut visual, |view, cx| {
        super::super::tick_hovered_meter_isolated(view, cx)
    });
    assert_eq!(
        before,
        slot_frame(&mut visual),
        "the clock follows audio, not repaints"
    );
    for _ in 0..10 {
        fixture.backend.render(&mut [[0.0; 2]; 512]).unwrap();
    }
    editor.update(&mut visual, |view, cx| {
        super::super::tick_hovered_meter_isolated(view, cx)
    });
    let after = slot_frame(&mut visual);
    assert_ne!(before.0.x, after.0.x, "cycle progress");
    assert_ne!(before.1, after.1, "map strength");
    editor.read_with(cx, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().revision, revision);
        assert!(view.device_panel.mapping_source.is_none());
        assert!(!view.edit_pending());
    });
    visual.simulate_click(toggle, modifiers);
    visual.run_until_parked();
    assert!(visual.debug_bounds("modulation-slot-playhead").is_none());
    assert!(visual.debug_bounds("modulation-slot-pulse").is_none());
    visual.simulate_click(toggle, modifiers);
    assert_eq!(after, slot_frame(&mut visual));
    visual.simulate_click(slot.center(), modifiers);
    visual.run_until_parked();
    let field = super::super::tests::modulator_control_position(
        &mut visual,
        format!("modulation-route-{}-depth", route.value()),
        true,
    );
    let detail = visual
        .debug_bounds("modulation-source-detail")
        .expect("expanded chart");
    let tip = visual
        .debug_bounds("modulation-detail-playhead")
        .expect("expanded cursor")
        .center();
    let ring = visual
        .debug_bounds(Box::leak(
            format!("host-slot-ring-mod-{}", source.value()).into_boxed_str(),
        ))
        .unwrap();
    let slot_dot = visual
        .debug_bounds("modulation-slot-playhead")
        .unwrap()
        .center();
    assert!(detail.contains(&tip) && ring.contains(&slot_dot));
    let x = |pt: Point<Pixels>, bounds: Bounds<Pixels>| {
        f32::from(pt.x - bounds.left()) / f32::from(bounds.size.width)
    };
    assert!((x(slot_dot, ring) - x(tip, detail)).abs() < 0.1);
    let original = position(&mut visual);
    visual.simulate_mouse_down(field, MouseButton::Left, modifiers);
    let zero = gpui::point(field.x, field.y + px(10.0));
    visual.simulate_mouse_move(zero, Some(MouseButton::Left), modifiers);
    let scaled = position(&mut visual);
    assert_ne!(
        original, scaled,
        "depth must change the marker before mouse-up"
    );
    editor.read_with(cx, |view, _| {
        assert_eq!(view.state.as_ref().unwrap().revision, revision);
        assert!(!view.edit_pending());
    });
    visual.simulate_keystrokes("escape");
    visual.simulate_mouse_up(zero, MouseButton::Left, modifiers);
    assert_eq!(position(&mut visual), original);
    visual.simulate_mouse_down(field, MouseButton::Left, modifiers);
    visual.simulate_mouse_move(zero, Some(MouseButton::Left), modifiers);
    assert_eq!(position(&mut visual), scaled);
    visual.simulate_mouse_up(zero, MouseButton::Left, modifiers);
    for _ in 0..2 {
        editor.update(cx, |_, cx| cx.notify());
        assert_eq!(position(&mut visual), scaled);
    }
    fixture.finish(cx);
}
