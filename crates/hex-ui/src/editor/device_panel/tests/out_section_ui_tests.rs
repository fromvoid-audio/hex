//! Focused UI tests for the far-right collapsible, resizable, independently
//! scrollable device chain `out` section across tracks, groups, returns, and Main.
use super::*;
use hex_project::{DeviceChainSection, TrackCommand};

fn pump(editor: &Entity<EditorView>, visual: &mut VisualTestContext) {
    pump_until(editor, visual, |view| !view.edit_pending());
    visual.run_until_parked();
}

fn click_selector(visual: &mut VisualTestContext, selector: &str) -> Bounds<Pixels> {
    let leaked: &'static str = Box::leak(selector.to_owned().into_boxed_str());
    let bounds = visual
        .debug_bounds(leaked)
        .unwrap_or_else(|| panic!("expected debug selector `{selector}`"));
    visual.simulate_click(bounds.center(), Modifiers::default());
    visual.run_until_parked();
    bounds
}

fn focus_owner(
    editor: &Entity<EditorView>,
    visual: &mut VisualTestContext,
    owner: DevicePanelOwner,
) {
    editor.update(&mut *visual, |view, cx| {
        view.selected_track = match owner {
            DevicePanelOwner::Track(id) => Some(id),
            _ => None,
        };
        view.session_grid.focused_return = match owner {
            DevicePanelOwner::Return(id) => Some(id),
            _ => None,
        };
        view.device_panel.main_selected =
            (owner == DevicePanelOwner::Main).then_some(view.project_generation);
        cx.notify();
    });
    visual.run_until_parked();
    editor.read_with(visual, |view, _| {
        assert_eq!(view.device_panel.owner, Some(owner));
    });
}

fn all_owners_fixture(
    cx: &mut TestAppContext,
) -> (
    gpui::AnyWindowHandle,
    Entity<EditorView>,
    TrackId,
    TrackId,
    hex_project::ReturnId,
    DeviceId,
) {
    let (service, _, track, utility, _, _) = actor_utility_fixture();
    service
        .submit(Request::Edit(Command::from(TrackCommand::GroupTracks {
            tracks: hex_project::TrackSelectionIds::new(&[track]).unwrap(),
            name: "bus".into(),
        })))
        .unwrap();
    let group_event = receive_service_event(&service);
    let group_track = match group_event.created {
        Some(Created::Track(id)) => id,
        other => panic!("expected group track, got {other:?}"),
    };
    service
        .submit(Request::Edit(Command::from(TrackCommand::AddReturnTrack {
            name: "verb".into(),
        })))
        .unwrap();
    let state = receive_service_event(&service).state;
    let return_id = state.project.return_tracks()[0].id();
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    (handle, editor, track, group_track, return_id, utility)
}

fn assert_out_c_border(visual: &mut VisualTestContext, resizing: bool) {
    let pane = visual
        .debug_bounds("device-out-section")
        .expect("out section bounds");
    let border_bounds = visual
        .debug_bounds("device-out-border")
        .expect("out section C-shape border");
    let panel = visual.debug_bounds("device-panel").expect("device panel");
    let scroll = visual
        .debug_bounds("device-out-scroll")
        .expect("out scroll rail");
    let handle = visual
        .debug_bounds("device-out-resize-handle")
        .expect("out resize handle");

    assert_eq!(
        border_bounds, pane,
        "C-shape border must frame the out pane"
    );
    assert!(
        (pane.right() - panel.right()).abs() <= px(0.5),
        "C-shape must extend flush to the right edge of the device panel: pane={pane:?} panel={panel:?}"
    );
    assert!(
        handle.left() < pane.left() && pane.left() < handle.right(),
        "resize handle must straddle the C-shape's left vertical edge: handle={handle:?} pane={pane:?}"
    );
    assert!(
        handle.right() <= scroll.left(),
        "resize handle must not overlap the out scroll rail: handle={handle:?} scroll={scroll:?}"
    );

    let scale = visual.update(|window, _| window.scale_factor());
    let expected_width = px(if resizing {
        super::super::out_section::OUT_RESIZE_BORDER_WIDTH
    } else {
        super::super::out_section::OUT_BORDER_WIDTH
    })
    .scale(scale);
    let expected_radius = px(super::super::out_section::OUT_BORDER_RADIUS).scale(scale);
    let expected_color =
        gpui::Hsla::from(rgb(theme::color_in(&*visual, theme::PaletteRole::Primary)));

    let (color, widths, _) = visual
        .rendered_border("device-out-border")
        .expect("painted C-shape primary border");
    assert_eq!(
        visual
            .rendered_quad_paint_layers("device-out-border", false)
            .len(),
        1,
        "only the out-section surface background should fill the pane bounds; border overlay stays transparent"
    );
    assert_eq!(
        color, expected_color,
        "C-shape border must use primary color"
    );
    assert_eq!(
        [widths.top, widths.right, widths.bottom, widths.left],
        [
            expected_width,
            px(0.0).scale(scale),
            expected_width,
            expected_width,
        ],
        "C-shape border must stroke top, left, and bottom while staying open on the right"
    );

    let (corners, _) = visual
        .rendered_surface_geometry("device-out-section")
        .expect("rounded out section geometry");
    assert_eq!(
        [
            corners.top_left,
            corners.top_right,
            corners.bottom_right,
            corners.bottom_left,
        ],
        [
            expected_radius,
            px(0.0).scale(scale),
            px(0.0).scale(scale),
            expected_radius,
        ],
        "C-shape must curve into top-left and bottom-left corners and stay square on the right"
    );
}

#[gpui::test]
fn paste_at_right_edge_stays_in_the_clicked_chain_section(cx: &mut TestAppContext) {
    cx.update(crate::editor::bind_editor_keys);
    let (handle, editor, track, group, return_id, source) = all_owners_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1800.0), px(1050.0)));
    visual.run_until_parked();
    click_selector(
        &mut visual,
        &format!("device-drag-title-{}", source.value()),
    );
    visual.simulate_keystrokes("cmd-c");
    pump(&editor, &mut visual);
    for (owner, section) in [
        (DevicePanelOwner::Track(group), DeviceChainSection::Main),
        (
            DevicePanelOwner::Return(return_id),
            DeviceChainSection::Main,
        ),
        (DevicePanelOwner::Main, DeviceChainSection::Main),
        (DevicePanelOwner::Track(track), DeviceChainSection::Out),
        (DevicePanelOwner::Main, DeviceChainSection::Out),
    ] {
        focus_owner(&editor, &mut visual, owner);
        let rail = if section == DeviceChainSection::Out {
            if visual.debug_bounds("device-out-section").is_none() {
                click_selector(&mut visual, "device-out-toggle");
            }
            "device-out-scroll"
        } else {
            "device-chain-scroll"
        };
        // Start on the timeline so an unhandled click would route Cmd-V there.
        visual.update(|window, cx| editor.read_with(cx, |v, _| v.focus.focus(window)));
        let bounds = visual.debug_bounds(rail).expect("visible device rail");
        visual.simulate_click(
            point(bounds.right() - px(0.1), bounds.center().y),
            Modifiers::default(),
        );
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert!(
                view.device_panel.insertion_is_in_section(section, None),
                "{owner:?} {section:?}"
            );
        });
        visual.simulate_keystrokes("cmd-v");
        pump(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            assert!(
                view.error.is_none(),
                "{owner:?} {section:?} {:?}",
                view.error
            );
            let project = &view.state.as_ref().unwrap().project;
            let ids = section_chain_ids(project, owner, section);
            assert_eq!(ids.len(), 1, "{owner:?} {section:?}");
            assert_eq!(
                project.device(ids[0]).unwrap().state(),
                project.device(source).unwrap().state()
            );
        });
    }
}

#[gpui::test]
fn out_section_global_toggle_persists_across_all_owners_and_resizes_via_divider(
    cx: &mut TestAppContext,
) {
    let (handle, editor, track, group_track, return_id, _) = all_owners_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1400.0), px(800.0)));
    visual.run_until_parked();

    // Starts collapsed globally; no collapsed strip or headers remain in the device chain.
    assert!(visual.debug_bounds("device-panel-header").is_none());
    assert!(visual.debug_bounds("device-out-header").is_none());
    assert!(visual.debug_bounds("device-out-collapsed").is_none());
    assert!(visual.debug_bounds("device-out-section").is_none());
    assert!(visual.debug_bounds("device-out-border").is_none());
    assert!(visual.debug_bounds("device-out-resize-handle").is_none());
    let status = visual
        .debug_bounds("editor-status-bar")
        .expect("bottom status bar");
    let picker = visual
        .debug_bounds("clip-view-toggle-row")
        .expect("clip/device toggle row");
    let out_toggle = visual
        .debug_bounds("device-out-toggle")
        .expect("far-right status bar out toggle");
    assert!(out_toggle.top() >= status.top() && out_toggle.bottom() <= status.bottom());
    assert!(out_toggle.right() <= status.right());
    assert!(
        out_toggle.left() >= picker.right(),
        "out toggle must sit to the right of clip/device controls: out={out_toggle:?} picker={picker:?}"
    );

    // Open via the far-right status bar toggle.
    click_selector(&mut visual, "device-out-toggle");
    assert!(visual.debug_bounds("device-out-header").is_none());
    assert!(visual.debug_bounds("device-out-collapsed").is_none());
    let initial_out = visual
        .debug_bounds("device-out-section")
        .expect("expanded out section");
    let panel = visual.debug_bounds("device-panel").expect("device panel");
    let initial_ratio = f32::from(initial_out.size.width) / f32::from(panel.size.width);
    assert!(
        (0.30..=0.40).contains(&initial_ratio),
        "default out section ratio should be ~35%, got {initial_ratio}"
    );
    assert_out_c_border(&mut visual, false);

    // Stays open across ordinary track, group track, return track, and Main.
    for owner in [
        DevicePanelOwner::Track(group_track),
        DevicePanelOwner::Return(return_id),
        DevicePanelOwner::Main,
        DevicePanelOwner::Track(track),
    ] {
        focus_owner(&editor, &mut visual, owner);
        assert!(
            visual.debug_bounds("device-out-section").is_some(),
            "out section should remain open on {owner:?}"
        );
        assert!(visual.debug_bounds("device-out-resize-handle").is_some());
        assert_out_c_border(&mut visual, false);
    }

    // Drag vertical divider left to widen the out section.
    let divider = visual
        .debug_bounds("device-out-resize-handle")
        .expect("resize handle");
    visual.simulate_mouse_down(divider.center(), MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    assert_out_c_border(&mut visual, true);
    visual.simulate_mouse_move(
        point(divider.center().x - px(140.0), divider.center().y),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.simulate_mouse_up(
        point(divider.center().x - px(140.0), divider.center().y),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.run_until_parked();
    let widened = visual
        .debug_bounds("device-out-section")
        .expect("widened out section");
    assert!(
        widened.size.width > initial_out.size.width + px(80.0),
        "dragging divider left should widen out section: before={:?} after={:?}",
        initial_out.size.width,
        widened.size.width
    );
    assert_out_c_border(&mut visual, false);

    // Collapse globally via the far-right status bar toggle and confirm it stays collapsed across owners.
    click_selector(&mut visual, "device-out-toggle");
    assert!(visual.debug_bounds("device-out-section").is_none());
    assert!(visual.debug_bounds("device-out-border").is_none());
    assert!(visual.debug_bounds("device-out-collapsed").is_none());
    assert!(visual.debug_bounds("device-out-toggle").is_some());
    for owner in [
        DevicePanelOwner::Main,
        DevicePanelOwner::Return(return_id),
        DevicePanelOwner::Track(group_track),
    ] {
        focus_owner(&editor, &mut visual, owner);
        assert!(visual.debug_bounds("device-out-section").is_none());
        assert!(visual.debug_bounds("device-out-collapsed").is_none());
    }
}

#[gpui::test]
fn out_section_picker_adds_effects_only_and_keeps_out_locked_at_end(cx: &mut TestAppContext) {
    let (handle, editor, track, group_track, return_id, existing_utility) = all_owners_fixture(cx);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1800.0), px(800.0)));
    visual.run_until_parked();

    click_selector(&mut visual, "device-out-toggle");

    // Open out picker on ordinary track via the leading `+` slot: effects allowed, instruments & MIDI processors excluded.
    click_selector(&mut visual, "device-out-empty-add");
    assert!(visual.debug_bounds("device-add-menu").is_some());
    assert!(
        visual
            .debug_bounds("add-native-instrument-hex.instrument.operator")
            .is_none(),
        "out section picker must not list instruments"
    );
    visual.simulate_keystrokes("utility");
    visual.run_until_parked();
    click_selector(&mut visual, "add-native-effect-hex.utility");
    pump(&editor, &mut visual);

    let out_device = editor.read_with(&visual, |view, _| {
        let track_ref = view.state.as_ref().unwrap().project.track(track).unwrap();
        assert_eq!(track_ref.main_devices().len(), 1);
        assert_eq!(track_ref.main_devices()[0].id(), existing_utility);
        assert_eq!(track_ref.out_devices().len(), 1);
        track_ref.out_devices()[0].id()
    });

    // Adding after the last main device appends to Main BEFORE the locked Out device.
    device_add::reveal_and_click_after(&editor, &mut visual, existing_utility);
    visual.simulate_keystrokes("utility");
    visual.run_until_parked();
    click_selector(&mut visual, "add-native-effect-hex.utility");
    pump(&editor, &mut visual);

    editor.read_with(&visual, |view, _| {
        let track_ref = view.state.as_ref().unwrap().project.track(track).unwrap();
        assert_eq!(track_ref.main_devices().len(), 2);
        assert_eq!(track_ref.out_devices().len(), 1);
        assert_eq!(track_ref.out_devices()[0].id(), out_device);
        assert_eq!(track_ref.devices().last().unwrap().id(), out_device);
    });

    // Adding via `#device-out-empty-add` works on Group, Return, and Main too.
    for (owner, entry_selector) in [
        (
            DevicePanelOwner::Track(group_track),
            "add-native-effect-hex.utility",
        ),
        (
            DevicePanelOwner::Return(return_id),
            "add-return-effect-hex.utility",
        ),
        (DevicePanelOwner::Main, "add-main-effect-hex.utility"),
    ] {
        focus_owner(&editor, &mut visual, owner);
        click_selector(&mut visual, "device-out-empty-add");
        visual.simulate_keystrokes("utility");
        visual.run_until_parked();
        click_selector(&mut visual, entry_selector);
        pump(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            let project = &view.state.as_ref().unwrap().project;
            let main_ids = section_chain_ids(project, owner, DeviceChainSection::Main);
            let out_ids = section_chain_ids(project, owner, DeviceChainSection::Out);
            assert!(main_ids.is_empty(), "main should remain empty on {owner:?}");
            assert_eq!(out_ids.len(), 1, "expected 1 out effect on {owner:?}");
        });
    }
}

#[gpui::test]
fn out_section_drag_drop_moves_between_sections_auto_opens_and_scrolls_independently(
    cx: &mut TestAppContext,
) {
    let (service, _, track, first, _, _) = actor_utility_fixture();
    let utility = hex_lattice_contract::DeviceTypeId::from_static("hex.utility");
    service
        .submit(Request::AddNativeDevice {
            track,
            class: NativeDeviceClass::Effect,
            type_id: Box::new(utility),
            before: None,
        })
        .unwrap();
    let state = receive_service_event(&service).state;
    let second = state.project.track(track).unwrap().devices()[1].id();
    let instrument = state
        .project
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();

    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1800.0), px(800.0)));
    visual.run_until_parked();

    // Drag `second` onto the collapsed `out` status-bar toggle: auto-opens and moves into Out.
    let drag_start = visual
        .debug_bounds(Box::leak(
            format!("device-drag-title-{}", second.value()).into_boxed_str(),
        ))
        .expect("second title")
        .center();
    let out_toggle = visual
        .debug_bounds("device-out-toggle")
        .expect("status bar out toggle")
        .center();
    visual.simulate_mouse_down(drag_start, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(
        point(drag_start.x + px(12.0), drag_start.y),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.simulate_mouse_move(out_toggle, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(out_toggle, MouseButton::Left, Modifiers::default());
    pump(&editor, &mut visual);

    editor.read_with(&visual, |view, _| {
        assert!(view.device_panel.out_section.open);
        let track_ref = view.state.as_ref().unwrap().project.track(track).unwrap();
        assert_eq!(
            track_ref
                .main_devices()
                .iter()
                .map(hex_project::Device::id)
                .collect::<Vec<_>>(),
            vec![first]
        );
        assert_eq!(
            track_ref
                .out_devices()
                .iter()
                .map(hex_project::Device::id)
                .collect::<Vec<_>>(),
            vec![second]
        );
    });

    // Drag `first` from Main onto `second` inside Out (left half) -> Out has [first, second].
    let first_title = visual
        .debug_bounds(Box::leak(
            format!("device-drag-title-{}", first.value()).into_boxed_str(),
        ))
        .expect("first title")
        .center();
    let second_card = visual
        .debug_bounds(Box::leak(
            format!("device-drop-card-{}", second.value()).into_boxed_str(),
        ))
        .expect("second out card");
    let before_second = point(second_card.left() + px(8.0), second_card.center().y);
    visual.simulate_mouse_down(first_title, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(
        point(first_title.x + px(12.0), first_title.y),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.simulate_mouse_move(before_second, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(before_second, MouseButton::Left, Modifiers::default());
    pump(&editor, &mut visual);

    editor.read_with(&visual, |view, _| {
        let track_ref = view.state.as_ref().unwrap().project.track(track).unwrap();
        assert!(track_ref.main_devices().is_empty());
        assert_eq!(
            track_ref
                .out_devices()
                .iter()
                .map(hex_project::Device::id)
                .collect::<Vec<_>>(),
            vec![first, second]
        );
    });

    // Dragging an instrument onto the Out end target is refused cleanly.
    let instrument_title = visual
        .debug_bounds(Box::leak(
            format!("device-drag-title-{}", instrument.value()).into_boxed_str(),
        ))
        .expect("instrument title")
        .center();
    let out_end = visual
        .debug_bounds(Box::leak(
            format!("device-out-drop-end-{}", track.value()).into_boxed_str(),
        ))
        .expect("out end drop target")
        .center();
    visual.simulate_mouse_down(instrument_title, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(
        point(instrument_title.x + px(12.0), instrument_title.y),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.simulate_mouse_move(out_end, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(out_end, MouseButton::Left, Modifiers::default());
    pump(&editor, &mut visual);

    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.device_panel.message.as_deref(),
            Some("out section accepts effects only")
        );
        let track_ref = view.state.as_ref().unwrap().project.track(track).unwrap();
        assert_eq!(track_ref.instrument().unwrap().id(), instrument);
        assert_eq!(track_ref.out_devices().len(), 2);
    });

    // Drag `first` back from Out into Main end target -> Main=[first], Out=[second].
    let first_out_title = visual
        .debug_bounds(Box::leak(
            format!("device-drag-title-{}", first.value()).into_boxed_str(),
        ))
        .expect("first out title")
        .center();
    let main_end = visual
        .debug_bounds(Box::leak(
            format!("device-drop-end-{}", track.value()).into_boxed_str(),
        ))
        .expect("main end drop target")
        .center();
    visual.simulate_mouse_down(first_out_title, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(
        point(first_out_title.x - px(12.0), first_out_title.y),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.simulate_mouse_move(main_end, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    visual.simulate_mouse_up(main_end, MouseButton::Left, Modifiers::default());
    pump(&editor, &mut visual);

    editor.read_with(&visual, |view, _| {
        let track_ref = view.state.as_ref().unwrap().project.track(track).unwrap();
        assert_eq!(
            track_ref
                .main_devices()
                .iter()
                .map(hex_project::Device::id)
                .collect::<Vec<_>>(),
            vec![first]
        );
        assert_eq!(
            track_ref
                .out_devices()
                .iter()
                .map(hex_project::Device::id)
                .collect::<Vec<_>>(),
            vec![second]
        );
    });

    // Independent horizontal scroll and middle-mouse panning for Main vs Out.
    for _ in 0..4 {
        let (generation, rev) = editor.read_with(&visual, |view, _| {
            (
                view.project_generation,
                view.state.as_ref().unwrap().revision,
            )
        });
        editor.update(&mut visual, |view, _| {
            assert!(
                view.enqueue_catalog_device(Request::LoadTrackCatalogDevice {
                    project_generation: generation,
                    revision: rev,
                    track,
                    class: NativeDeviceClass::Effect,
                    type_id: utility,
                    placement: hex_session::service::TrackCatalogPlacement::InsertInOut {
                        before: None,
                    },
                    control: Arc::new(hex_session::service::PluginEffectControl::default()),
                })
            );
        });
        pump(&editor, &mut visual);
    }
    editor.update(&mut visual, |view, cx| {
        view.device_panel
            .out_section
            .scroll
            .set_offset(point(px(0.0), px(0.0)));
        cx.notify();
    });
    visual.run_until_parked();
    let out_rail = visual
        .debug_bounds("device-out-scroll")
        .expect("out scroll rail");
    let second_selector: &'static str =
        Box::leak(format!("device-drop-card-{}", second.value()).into_boxed_str());
    let card_before = visual
        .debug_bounds(second_selector)
        .expect("visible out device card");
    let pan_start = out_rail.center();
    visual.simulate_mouse_down(pan_start, MouseButton::Middle, Modifiers::default());
    let pan_outside = point(pan_start.x - px(120.0), out_rail.origin.y - px(20.0));
    visual.simulate_mouse_move(pan_outside, Some(MouseButton::Middle), Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(
            view.device_panel.navigation.is_active(),
            "middle-mouse pan on out rail must hold navigation capture"
        );
        assert_eq!(
            view.device_panel.out_section.scroll.offset().x,
            px(-120.0),
            "middle-mouse drag on out rail must pan out_section.scroll"
        );
        assert_eq!(
            view.device_panel.chain_window.scroll.offset().x,
            px(0.0),
            "middle-mouse panning out section must not move main chain scroll"
        );
    });
    let card_after = visual
        .debug_bounds(second_selector)
        .expect("panned out device card");
    assert_eq!(
        card_after.origin.x,
        card_before.origin.x - px(120.0),
        "out device card must shift by the middle-mouse pan delta"
    );
    // Pan back right before releasing to verify bidirectional middle-mouse panning.
    let pan_back = point(pan_start.x - px(40.0), out_rail.origin.y - px(20.0));
    visual.simulate_mouse_move(pan_back, Some(MouseButton::Middle), Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.device_panel.out_section.scroll.offset().x,
            px(-40.0),
            "middle-mouse drag right on out rail must pan back toward start"
        );
    });
    visual.simulate_mouse_up(pan_back, MouseButton::Middle, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(
            !view.device_panel.navigation.is_active(),
            "releasing middle mouse outside rail must end out pan capture"
        );
    });
    // Collapsing the out section mid-pan cancels the active out navigation gesture.
    visual.simulate_mouse_down(pan_start, MouseButton::Middle, Modifiers::default());
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(view.device_panel.navigation.is_active());
    });
    editor.update_in(&mut visual, |view, window, cx| {
        super::super::out_section::collapse_out_section(view, window, cx);
    });
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(
            !view.device_panel.navigation.is_active(),
            "collapsing out section must cancel an active out pan gesture"
        );
    });
}

#[gpui::test]
fn out_section_collapsed_cmd_a_duplicate_collapse_cleanup_and_escape_resize(
    cx: &mut TestAppContext,
) {
    cx.update(crate::editor::bind_editor_keys);
    let (service, state, track, main_dev, _, _) = actor_utility_fixture();
    let utility = hex_lattice_contract::DeviceTypeId::from_static("hex.utility");
    let (handle, editor) = actor_editor_window(cx, service, state, track);
    let mut visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1800.0), px(720.0)));
    visual.run_until_parked();

    // Add one device into Out.
    let (generation, rev) = editor.read_with(&visual, |view, _| {
        (
            view.project_generation,
            view.state.as_ref().unwrap().revision,
        )
    });
    editor.update(&mut visual, |view, _| {
        assert!(
            view.enqueue_catalog_device(Request::LoadTrackCatalogDevice {
                project_generation: generation,
                revision: rev,
                track,
                class: NativeDeviceClass::Effect,
                type_id: utility,
                placement: hex_session::service::TrackCatalogPlacement::InsertInOut {
                    before: None,
                },
                control: Arc::new(hex_session::service::PluginEffectControl::default()),
            })
        );
    });
    pump(&editor, &mut visual);
    let out_dev = editor.read_with(&visual, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .out_devices()[0]
            .id()
    });

    // 1. Collapsed Out: Cmd+A selects only Main devices (never hidden Out).
    editor.read_with(&visual, |view, _| {
        assert!(!view.device_panel.out_section.open);
    });
    editor.update_in(&mut visual, |view, window, cx| {
        view.device_panel.select_only(Some(main_dev));
        view.device_panel.focus_device(main_dev, cx).focus(window);
        cx.notify();
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("cmd-a");
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(view.device_panel.is_selected(main_dev));
        assert!(
            !view.device_panel.is_selected(out_dev),
            "Cmd+A while out section is collapsed must not select hidden out devices"
        );
    });

    // 2. Duplicating the last Main effect (before: None) must NOT select hidden Out devices.
    editor.update_in(&mut visual, |view, window, cx| {
        view.device_panel.select_only(Some(main_dev));
        view.device_panel.focus_device(main_dev, cx).focus(window);
        cx.notify();
    });
    visual.run_until_parked();
    visual.simulate_keystrokes("d");
    pump(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        let track_ref = view.state.as_ref().unwrap().project.track(track).unwrap();
        assert_eq!(track_ref.main_devices().len(), 2);
        let duplicated = track_ref.main_devices()[1].id();
        assert_eq!(view.device_panel.selected_device, Some(duplicated));
        assert!(
            !view.device_panel.is_selected(out_dev),
            "duplicating last Main device must never pull hidden Out devices into selection"
        );
    });

    // 3. Open Out, select + focus Out device, duplicate inside Out (DuplicateInSection),
    //    open Out picker, then collapse Out: must clear out selection, close Out picker,
    //    empty out chain_window, and move focus.
    click_selector(&mut visual, "device-out-toggle");
    editor.update_in(&mut visual, |view, window, cx| {
        view.device_panel.select_only(Some(out_dev));
        view.device_panel.focus_action_card(out_dev, window, cx);
        cx.notify();
    });
    visual.run_until_parked();
    editor.update_in(&mut visual, |view, window, cx| {
        assert!(view.device_panel.out_section.chain_window.contains(out_dev));
        assert_eq!(
            view.device_panel.focused_device(window, cx),
            Some(out_dev),
            "focused_device must resolve focused Out devices"
        );
    });
    visual.simulate_keystrokes("d");
    pump(&editor, &mut visual);
    let dup_out = editor.read_with(&visual, |view, _| {
        let track_ref = view.state.as_ref().unwrap().project.track(track).unwrap();
        assert_eq!(track_ref.out_devices().len(), 2);
        let dup_out = track_ref.out_devices()[1].id();
        assert_eq!(
            view.device_panel.selected_device,
            Some(dup_out),
            "DuplicateInSection must select the newly duplicated Out device"
        );
        dup_out
    });
    device_add::reveal_and_click_after(&editor, &mut visual, dup_out);
    editor.read_with(&visual, |view, _| {
        assert!(view.device_panel.add_menu_open);
    });
    editor.update_in(&mut visual, |view, window, cx| {
        super::super::out_section::collapse_out_section(view, window, cx);
    });
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(!view.device_panel.out_section.open);
        assert!(!view.device_panel.add_menu_open);
        assert!(view.device_panel.add_menu_target.is_none());
        assert!(!view.device_panel.is_selected(out_dev));
        assert!(
            !view.device_panel.out_section.chain_window.contains(out_dev),
            "collapsing out must clear out_section.chain_window"
        );
    });
    // Re-open and collapse via the status-bar toggle directly.
    click_selector(&mut visual, "device-out-toggle");
    click_selector(&mut visual, "device-out-toggle");
    editor.read_with(&visual, |view, _| {
        assert!(!view.device_panel.out_section.open);
    });

    // 4. Open Out, start resizing divider, verify Escape cancels and restores prior width.
    click_selector(&mut visual, "device-out-toggle");
    let before_fraction = editor.read_with(&visual, |view, _| {
        view.device_panel.out_section.width_fraction
    });
    let divider = visual
        .debug_bounds("device-out-resize-handle")
        .expect("resize handle")
        .center();
    visual.simulate_mouse_down(divider, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(
        point(divider.x - px(120.0), divider.y),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(view.device_panel.out_section.is_resizing());
        assert!(
            (view.device_panel.out_section.width_fraction - before_fraction).abs() > 0.01,
            "dragging divider should change width_fraction"
        );
    });
    // Tab must be blocked while resizing out section.
    let mode_before = editor.read_with(&visual, |view, _| view.mode);
    visual.simulate_keystrokes("tab");
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.mode, mode_before,
            "Tab must not switch workspace while resizing out"
        );
    });
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    editor.read_with(&visual, |view, _| {
        assert!(!view.device_panel.out_section.is_resizing());
        assert!(
            (view.device_panel.out_section.width_fraction - before_fraction).abs() < 1e-4,
            "Escape must cancel out resize and restore prior width_fraction"
        );
    });

    // 5. Short viewport renders #clip-detail-viewport and its scroll indicator.
    visual.simulate_resize(size(px(880.0), px(340.0)));
    visual.run_until_parked();
    assert!(visual.debug_bounds("clip-detail-viewport").is_some());
    assert!(
        visual
            .debug_bounds("clip-detail-viewport-scrollbar")
            .is_some()
    );
}
