//! Passive, independently repainted indicators. The display tick borrows the
//! audible endpoint only while sampling. No UI entity retains the audio graph.
use super::*;
use std::sync::atomic::Ordering::Relaxed;

pub(in crate::editor::device_panel) struct Tick;
impl gpui::EventEmitter<Tick> for EditorView {}

#[derive(Clone, Copy)]
pub(super) enum Signal {
    Source(ModulationSourceId),
    Route(DeviceModulationRoute),
    Target(DeviceAutomationTarget, f32),
}

impl Signal {
    pub(super) fn position(
        self,
        bank: &DeviceModulation,
        preview: Option<(ModulationRouteId, ModulationAmount)>,
        read: impl Fn(ModulationSourceId, ModulationOutputId) -> Option<f32>,
    ) -> Option<f32> {
        let contribution = |route: &DeviceModulationRoute| {
            let sample = read(route.source, route.output)?;
            Some(route_contribution(sample, &display_route(*route, preview)))
        };
        let position = match self {
            Self::Source(id) => 0.5 + 0.5 * read(id, ModulationOutputId::MAIN)?,
            Self::Route(route) => 0.5 + 0.5 * contribution(&route)?,
            Self::Target(target, base) => {
                let mut sum = f64::from(base);
                for route in bank.routes().iter().filter(|r| r.enabled && matches!(
                    r.destination, ModulationDestination::Device { target: t, .. } if t == target
                )) {
                    if bank.sources().iter().any(|s| s.id == route.source && s.enabled) {
                        sum += f64::from(contribution(route)?);
                    }
                }
                sum as f32
            }
        };
        Some(position.clamp(0.0, 1.0))
    }

    fn sample(self, view: &EditorView, device: DeviceId) -> Option<f32> {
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
            |id, output| meter.modulation_sample(id, output),
        )
    }
}

struct Indicator {
    position: Option<f32>,
    origin: f32,
    color: u32,
    _tick: Subscription,
}

impl Render for Indicator {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rail = div().relative().size_full();
        let Some(position) = self.position else {
            return rail;
        };
        let color = self.color;
        let origin = self.origin;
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
    let editor = cx.entity();
    let position = signal.sample(view, device);
    let indicator = cx.new(|cx: &mut Context<Indicator>| Indicator {
        position,
        origin: match signal {
            Signal::Target(_, base) => base,
            _ => 0.5,
        },
        color,
        _tick: cx.subscribe(&editor, move |this, editor, _: &Tick, cx| {
            let next = signal.sample(editor.read(cx), device);
            if this.position != next {
                this.position = next;
                cx.notify();
            }
        }),
    });
    div()
        .absolute()
        .bottom_0()
        .left_0()
        .right_0()
        .h(px(3.0))
        .child(view.device_overlay_slot_or_inline(indicator))
        .into_any_element()
}

#[cfg(all(test, feature = "ui-test-support"))]
#[gpui::test]
fn modulation_panel_live_lfo_moves_gain_without_edits(cx: &mut gpui::TestAppContext) {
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
    edit(cx, Edit::Add(SourceKind::Lfo));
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
            0.5,
        ),
    );
    let mut visual = gpui::VisualTestContext::from_window(fixture.handle, cx);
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
    visual.run_until_parked();
    let position = |visual: &mut gpui::VisualTestContext| {
        visual.run_until_parked();
        visual.update(|window, cx| window.draw(cx).clear());
        visual
            .debug_bounds("modulation-live-marker")
            .expect("mapped gain indicator")
            .center()
            .x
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
    let down = gpui::point(target.x, target.y + px(50.0));
    visual.simulate_mouse_down(target, MouseButton::Left, modifiers);
    visual.simulate_mouse_move(down, Some(MouseButton::Left), modifiers);
    assert_ne!(mapped, position(&mut visual));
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
    let field = super::super::tests::modulator_control_position(
        &mut visual,
        format!("modulation-route-{}-depth", route.value()),
        true,
    );
    let original = position(&mut visual);
    visual.simulate_mouse_down(field, MouseButton::Left, modifiers);
    let zero = gpui::point(field.x, field.y + px(50.0));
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
