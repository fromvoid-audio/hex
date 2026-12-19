//! Canonical names and colors in the actual resident header, including blank-area input.
use super::*;
fn setup(
    cx: &mut TestAppContext,
) -> (
    Arc<Environment>,
    VisualTestContext,
    Entity<EditorView>,
    [TrackId; 2],
) {
    let (environment, handle, editor) = clip_drag_ui_test::upper_rail_owned_fixture(cx);
    let visual = VisualTestContext::from_window(handle, cx);
    visual.simulate_resize(size(px(1280.), px(800.)));
    visual.run_until_parked();
    let tracks = editor.read_with(&visual, |v, _| {
        let t = v.state.as_ref().unwrap().project.tracks();
        assert_eq!(
            v.audio_pub.document_audio_mode,
            hex_session::DocumentAudioMode::Resident
        );
        [t[0].id(), t[1].id()]
    });
    (environment, visual, editor, tracks)
}
fn blank(visual: &mut VisualTestContext, track: TrackId) -> gpui::Point<Pixels> {
    let area = bounds(visual, "track-name-area", track.value());
    point(area.right() - px(6.), area.bottom() - px(4.))
}
fn assert_color(visual: &mut VisualTestContext, editor: &Entity<EditorView>, track: TrackId) {
    let expected = editor.read_with(visual, |v, cx| {
        let c = theme::element_colors(
            cx,
            v.state
                .as_ref()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .color(),
        );
        if v.tracks.selection.contains(track) {
            c.selected_track
        } else {
            c.muted
        }
    });
    assert_eq!(
        visual.rendered_background(selector("track-name-plate", track.value())),
        Some(gpui::rgb(expected).into())
    );
}

#[gpui::test]
fn colored_name_column_fills_compact_and_expanded_headers(cx: &mut TestAppContext) {
    let (_environment, mut visual, editor, tracks) = setup(cx);
    for group in [false, true] {
        let id = if group {
            editor.update(&mut visual, |view, _| {
                assert!(view.enqueue(hex_session::service::Request::Edit(
                    hex_project::Command::from(hex_project::TrackCommand::GroupTracks {
                        tracks: hex_project::TrackSelectionIds::new(&tracks).unwrap(),
                        name: "bus".into(),
                    })
                )))
            });
            clip_drag_ui_test::pump_move(&editor, &mut visual);
            editor.read_with(&visual, |view, _| {
                view.state
                    .as_ref()
                    .unwrap()
                    .project
                    .tracks()
                    .iter()
                    .find(|track| track.is_group())
                    .unwrap()
                    .id()
            })
        } else {
            tracks[0]
        };
        editor.update(&mut visual, |view, cx| {
            view.tracks
                .scroll
                .scroll_to_item(0, gpui::ScrollStrategy::Top);
            cx.notify();
        });
        visual.run_until_parked();
        let mut plate_width = None;
        for height in [22.0, 44.0, 154.0] {
            let header = bounds(&mut visual, "arrangement-track-header", id.value());
            let start = bounds(&mut visual, "track-height-resize", id.value()).center();
            let end = start + point(px(0.0), px(height - f32::from(header.size.height)));
            visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
            visual.run_until_parked();
            let plate = bounds(&mut visual, "track-name-plate", id.value());
            let header = bounds(&mut visual, "arrangement-track-header", id.value());
            let controls = bounds(&mut visual, "track-controls", id.value());
            assert_color(&mut visual, &editor, id);
            assert_eq!(header.size.height, px(height));
            assert_eq!(plate.top(), header.top() + px(1.0));
            assert_eq!(plate.bottom(), header.bottom() - px(1.0));
            assert!(plate.right() <= controls.left());
            assert_eq!(
                *plate_width.get_or_insert(plate.size.width),
                plate.size.width
            );
            let header_fill = visual
                .rendered_background(selector("arrangement-track-header", id.value()))
                .unwrap();
            assert!(
                [
                    theme::PaletteRole::Surface,
                    theme::PaletteRole::Raised,
                    theme::PaletteRole::Hover
                ]
                .iter()
                .any(|role| header_fill == gpui::rgb(theme::color_in(&visual, *role)).into())
            );
        }
    }
}
#[gpui::test]
fn colored_name_column_is_readable_and_its_blank_area_selects_with_modifiers(
    cx: &mut TestAppContext,
) {
    let (_environment, mut visual, editor, tracks) = setup(cx);
    let original = editor.read_with(&visual, |v, _| v.state.as_ref().unwrap().project.snapshot());
    let name = bounds(&mut visual, "track-name", tracks[0].value());
    assert!(
        name.size.width >= px(100.),
        "ordinary desktop must leave room for track names: {name:?}"
    );
    for track in tracks {
        let area = bounds(&mut visual, "track-name-area", track.value());
        assert!(area.size.height >= px(36.));
        assert_color(&mut visual, &editor, track);
    }
    let at = blank(&mut visual, tracks[0]);
    visual.simulate_click(at, Modifiers::default());
    visual.run_until_parked();
    visual.update(|w, cx| {
        editor.read_with(cx, |v, _| {
            assert_eq!(v.selected_track, Some(tracks[0]));
            assert_eq!(v.selected_track_ids(), [tracks[0]]);
            assert!(v.track_header_focused(w));
        })
    });
    let at = blank(&mut visual, tracks[1]);
    visual.simulate_click(
        at,
        Modifiers {
            platform: true,
            ..Default::default()
        },
    );
    visual.run_until_parked();
    editor.read_with(&visual, |v, _| {
        assert!(tracks.iter().all(|id| v.selected_track_ids().contains(id)));
        assert_eq!(v.state.as_ref().unwrap().project.snapshot(), original);
        assert_eq!(v.worker_requests_pending, 0);
    });
    for track in tracks {
        assert_color(&mut visual, &editor, track);
    }
}
#[gpui::test]
fn name_color_and_inline_rename_follow_canonical_updates_and_undo(cx: &mut TestAppContext) {
    let (_environment, mut visual, editor, tracks) = setup(cx);
    let track = tracks[0];
    let original = editor.read_with(&visual, |v, _| {
        v.state
            .as_ref()
            .unwrap()
            .project
            .track(track)
            .unwrap()
            .name()
            .to_owned()
    });
    let name = "Long CANONICAL Track Name 🎹";
    edit(
        &editor,
        &mut visual,
        Command::from(hex_project::TrackCommand::RenameTrack {
            track,
            name: name.into(),
        }),
    );
    edit(
        &editor,
        &mut visual,
        Command::from(hex_project::TrackCommand::SetTrackColor {
            track,
            color: hex_project::ElementColor::Rose,
        }),
    );
    assert_color(&mut visual, &editor, track);
    let at = blank(&mut visual, track);
    visual.simulate_click(at, Modifiers::default());
    visual.simulate_keystrokes("cmd-r");
    visual.run_until_parked();
    assert!(visual.debug_bounds("track-name-input").is_some());
    editor.read_with(&visual, |v, _| assert!(v.tracks.name.is_editing()));
    let final_name = "UI CANONICAL Track Name 🎛";
    visual.simulate_input(final_name);
    visual.simulate_keystrokes("enter");
    clip_drag_ui_test::pump_move(&editor, &mut visual);
    editor.read_with(&visual, |v, _| {
        assert_eq!(
            v.state
                .as_ref()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .name(),
            final_name
        )
    });
    for _ in 0..3 {
        editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
        clip_drag_ui_test::pump_move(&editor, &mut visual);
    }
    assert_color(&mut visual, &editor, track);
    editor.read_with(&visual, |v, _| {
        assert_eq!(
            v.state
                .as_ref()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .name(),
            original
        )
    });
    for _ in 0..3 {
        editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Redo)));
        clip_drag_ui_test::pump_move(&editor, &mut visual);
    }
    assert_color(&mut visual, &editor, track);
    editor.read_with(&visual, |v, _| {
        assert_eq!(
            v.state
                .as_ref()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .name(),
            final_name
        )
    });
}
#[gpui::test]
fn colored_names_stay_bounded_when_headers_or_rows_are_compacted(cx: &mut TestAppContext) {
    let (_environment, mut visual, editor, tracks) = setup(cx);
    visual.simulate_resize(size(px(880.), px(540.)));
    visual.run_until_parked();
    for track in tracks {
        let header = bounds(&mut visual, "arrangement-track-header", track.value());
        let name = bounds(&mut visual, "track-name", track.value());
        let area = bounds(&mut visual, "track-name-area", track.value());
        assert!(name.size.width > px(0.));
        assert!(name.left() >= area.left() && name.right() <= area.right());
        assert!(area.left() >= header.left() && area.right() <= header.right());
    }
    let edge = bounds(&mut visual, "track-height-resize", tracks[0].value()).center();
    visual.simulate_mouse_down(edge, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(
        point(edge.x, px(0.)),
        MouseButton::Left,
        Modifiers::default(),
    );
    visual.run_until_parked();
    let header = bounds(&mut visual, "arrangement-track-header", tracks[0].value());
    let name = bounds(&mut visual, "track-name", tracks[0].value());
    assert_eq!(header.size.height, px(22.));
    assert!(name.top() >= header.top() && name.bottom() <= header.bottom());
    assert!(
        visual
            .debug_bounds(selector("track-volume", tracks[0].value()))
            .is_none()
    );
    editor.read_with(&visual, |v, _| assert_eq!(v.worker_requests_pending, 0));
}

#[gpui::test]
fn group_head_chamfers_lower_right_and_children_continue_background_gray_stripe(
    cx: &mut TestAppContext,
) {
    let (_environment, mut visual, editor, tracks) = setup(cx);
    // Add a third top-level track that stays ungrouped for comparison.
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(hex_session::service::Request::Edit(
            hex_project::Command::from(hex_project::TrackCommand::AddTrack {
                name: "ungrouped".into(),
            })
        )));
    });
    clip_drag_ui_test::pump_move(&editor, &mut visual);
    let ungrouped = editor.read_with(&visual, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .tracks()
            .last()
            .unwrap()
            .id()
    });

    // Nest tracks[0] inside an inner group, then group [inner, tracks[1]] in an outer group.
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(hex_session::service::Request::Edit(
            hex_project::Command::from(hex_project::TrackCommand::GroupTracks {
                tracks: hex_project::TrackSelectionIds::new(&[tracks[0]]).unwrap(),
                name: "inner".into(),
            })
        )));
    });
    clip_drag_ui_test::pump_move(&editor, &mut visual);
    let inner = editor.read_with(&visual, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .tracks()
            .iter()
            .find(|track| track.is_group())
            .unwrap()
            .id()
    });
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(hex_session::service::Request::Edit(
            hex_project::Command::from(hex_project::TrackCommand::GroupTracks {
                tracks: hex_project::TrackSelectionIds::new(&[inner, tracks[1]]).unwrap(),
                name: "outer".into(),
            })
        )));
    });
    clip_drag_ui_test::pump_move(&editor, &mut visual);
    let outer = editor.read_with(&visual, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .tracks()
            .iter()
            .find(|track| track.is_group() && track.id() != inner)
            .unwrap()
            .id()
    });
    visual.run_until_parked();

    let expected_bg: gpui::Background =
        gpui::rgb(theme::color_in(&visual, theme::PaletteRole::Background)).into();
    let scale = visual.update(|window, _| window.scale_factor());
    let chamfer = px(crate::editor::track_header::GROUP_CHAMFER).scale(scale);

    // Top-level ungrouped track has neither a group chamfer nor a cut stripe.
    assert!(
        visual
            .debug_bounds(selector("track-group-chamfer", ungrouped.value()))
            .is_none()
    );
    assert!(
        visual
            .debug_bounds(selector("track-group-cut-stripe", ungrouped.value()))
            .is_none()
    );

    let right_edge_bg_stripes =
        |visual: &mut VisualTestContext,
         prefix: &str,
         id: TrackId,
         plate: gpui::Bounds<gpui::ScaledPixels>| {
            visual
                .rendered_filled_quads(selector(prefix, id.value()))
                .into_iter()
                .filter(|(quad, fill)| {
                    *fill == expected_bg
                        && quad.top() == plate.top()
                        && quad.bottom() == plate.bottom()
                        && quad.right() == plate.right()
                        && quad.size.width < plate.size.width
                })
                .map(|(quad, _)| quad)
                .collect::<Vec<_>>()
        };

    // Outer group head (depth 0): chamfered lower-right corner, no straight right stripe.
    let outer_plate = bounds(&mut visual, "track-name-plate", outer.value());
    let outer_plate_scaled = outer_plate.scale(scale);
    let outer_chamfer = bounds(&mut visual, "track-group-chamfer", outer.value());
    assert_eq!(outer_chamfer, outer_plate);
    assert!(
        right_edge_bg_stripes(
            &mut visual,
            "track-group-chamfer",
            outer,
            outer_plate_scaled
        )
        .is_empty(),
        "depth-0 group head paints only its diagonal chamfer path, no right stripe quad"
    );

    // Direct child of outer group (depth 1): straight vertical UI-background-gray stripe
    // of width GROUP_CHAMFER flush with outer group plate's right edge.
    let direct_child = tracks[1];
    let direct_plate = bounds(&mut visual, "track-name-plate", direct_child.value()).scale(scale);
    let direct_name = bounds(&mut visual, "track-name", direct_child.value()).scale(scale);
    let direct_stripes = right_edge_bg_stripes(
        &mut visual,
        "track-group-cut-stripe",
        direct_child,
        direct_plate,
    );
    assert_eq!(direct_stripes.len(), 1);
    let direct_stripe = direct_stripes[0];
    assert_eq!(direct_stripe.size.width, chamfer);
    assert_eq!(direct_stripe.right(), outer_plate_scaled.right());
    assert_eq!(direct_stripe.right(), direct_plate.right());
    assert_eq!(direct_stripe.top(), direct_plate.top());
    assert_eq!(direct_stripe.bottom(), direct_plate.bottom());
    assert!(
        direct_name.right() <= direct_stripe.left(),
        "child track title must stay clear of its right-edge background stripe"
    );

    // Nested inner group (depth 1): carries outer group's background-gray stripe AND its own chamfer.
    let inner_plate = bounds(&mut visual, "track-name-plate", inner.value()).scale(scale);
    let inner_stripes =
        right_edge_bg_stripes(&mut visual, "track-group-chamfer", inner, inner_plate);
    assert_eq!(inner_stripes.len(), 1);
    let inner_stripe = inner_stripes[0];
    assert_eq!(inner_stripe.size.width, chamfer);
    assert_eq!(inner_stripe.right(), outer_plate_scaled.right());
    assert_eq!(inner_stripe.right(), inner_plate.right());

    // Grandchild inside nested inner group (depth 2): straight vertical stripe of width 2 * GROUP_CHAMFER.
    let grandchild = tracks[0];
    let grandchild_plate = bounds(&mut visual, "track-name-plate", grandchild.value()).scale(scale);
    let grandchild_name = bounds(&mut visual, "track-name", grandchild.value()).scale(scale);
    let grandchild_stripes = right_edge_bg_stripes(
        &mut visual,
        "track-group-cut-stripe",
        grandchild,
        grandchild_plate,
    );
    assert_eq!(grandchild_stripes.len(), 1);
    let grandchild_stripe = grandchild_stripes[0];
    assert_eq!(grandchild_stripe.size.width, chamfer * 2.0);
    assert_eq!(grandchild_stripe.right(), outer_plate_scaled.right());
    assert_eq!(grandchild_stripe.right(), grandchild_plate.right());
    assert!(grandchild_name.right() <= grandchild_stripe.left());
}

#[gpui::test]
fn track_headers_omit_lighter_left_strip_and_paint_single_pixel_dark_border(
    cx: &mut TestAppContext,
) {
    let (_environment, mut visual, editor, tracks) = setup(cx);
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(hex_session::service::Request::Edit(
            hex_project::Command::from(hex_project::TrackCommand::GroupTracks {
                tracks: hex_project::TrackSelectionIds::new(&[tracks[0]]).unwrap(),
                name: "bus".into(),
            })
        )));
    });
    clip_drag_ui_test::pump_move(&editor, &mut visual);
    let group = editor.read_with(&visual, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .tracks()
            .iter()
            .find(|track| track.is_group())
            .unwrap()
            .id()
    });
    let child = tracks[0];
    let ungrouped = tracks[1];
    visual.run_until_parked();

    let scale = visual.update(|window, _| window.scale_factor());
    let expected_border_color: gpui::Hsla =
        gpui::rgb(theme::color_in(&visual, theme::PaletteRole::Border)).into();
    let expected_border_width = px(1.0).scale(scale);

    // Every track header (group head, grouped child, and ungrouped track) renders a
    // single-pixel darker border around all four sides.
    for id in [group, child, ungrouped] {
        let (color, widths, _) = visual
            .rendered_border(selector("arrangement-track-header", id.value()))
            .expect("arrangement track header renders a border");
        assert_eq!(color, expected_border_color);
        assert_eq!(widths.top, expected_border_width);
        assert_eq!(widths.right, expected_border_width);
        assert_eq!(widths.bottom, expected_border_width);
        assert_eq!(widths.left, expected_border_width);
    }

    // Non-group tracks (both ungrouped and grouped children) have no lighter left strip:
    // the colored name plate starts flush inside the 1px border (or flush against the
    // parent group rail).
    assert!(
        visual
            .debug_bounds(selector("track-color-strip", ungrouped.value()))
            .is_none()
    );
    let ungrouped_header = bounds(&mut visual, "arrangement-track-header", ungrouped.value());
    let ungrouped_plate = bounds(&mut visual, "track-name-plate", ungrouped.value());
    assert_eq!(ungrouped_plate.left(), ungrouped_header.left() + px(1.0));
    assert_eq!(ungrouped_plate.top(), ungrouped_header.top() + px(1.0));
    assert_eq!(
        ungrouped_plate.bottom(),
        ungrouped_header.bottom() - px(1.0)
    );
    assert_color(&mut visual, &editor, ungrouped);

    assert!(
        visual
            .debug_bounds(selector("track-color-strip", child.value()))
            .is_none()
    );
    let child_header = bounds(&mut visual, "arrangement-track-header", child.value());
    let child_rail_selector =
        Box::leak(format!("track-group-rail-{}-{}", child.value(), group.value()).into_boxed_str());
    let child_rail = visual
        .debug_bounds(child_rail_selector)
        .expect("grouped child retains ancestor rail");
    let child_plate = bounds(&mut visual, "track-name-plate", child.value());
    assert_eq!(child_rail.left(), child_header.left() + px(1.0));
    assert_eq!(
        child_rail.size.width,
        px(crate::editor::track_hierarchy_indent::RAIL_WIDTH)
    );
    assert_eq!(child_plate.left(), child_rail.right());
    assert_eq!(child_plate.top(), child_header.top() + px(1.0));
    assert_eq!(child_plate.bottom(), child_header.bottom() - px(1.0));
    let (rail_border_color, rail_border_widths, _) = visual
        .rendered_border(child_rail_selector)
        .expect("grouped child rail renders a 1px dark right border");
    assert_eq!(rail_border_color, expected_border_color);
    assert_eq!(rail_border_widths.right, expected_border_width);
    assert_eq!(rail_border_widths.left, px(0.0).scale(scale));
    assert_eq!(rail_border_widths.top, px(0.0).scale(scale));
    assert_eq!(rail_border_widths.bottom, px(0.0).scale(scale));

    // Group head retains its matching-color rail cap (not a lighter accent strip) joined
    // seamlessly to its name plate, and both the group cap and child rail paint after their
    // headers' borders so the left spine flows unbroken from the group down through its children.
    let group_header = bounds(&mut visual, "arrangement-track-header", group.value());
    let group_cap = bounds(&mut visual, "track-color-strip", group.value());
    let group_plate = bounds(&mut visual, "track-name-plate", group.value());
    assert_eq!(group_cap.left(), group_header.left() + px(1.0));
    assert_eq!(group_cap.top(), group_header.top() + px(1.0));
    assert_eq!(group_cap.bottom(), group_header.bottom());
    assert_eq!(
        group_cap.size.width,
        px(crate::editor::track_hierarchy_indent::RAIL_FILL_WIDTH)
    );
    assert_eq!(group_plate.left(), group_cap.right());
    assert_eq!(
        group_cap.right(),
        child_rail.right() - px(crate::editor::track_hierarchy_indent::RAIL_BORDER_WIDTH)
    );
    assert!(
        visual
            .rendered_border(selector("track-color-strip", group.value()))
            .is_none(),
        "group head rail cap has no right border so it merges seamlessly with its name plate"
    );
    assert_eq!(
        visual.rendered_background(selector("track-color-strip", group.value())),
        visual.rendered_background(selector("track-name-plate", group.value()))
    );
    let assert_paints_over_header_borders =
        |visual: &mut VisualTestContext,
         header_sel: &'static str,
         rail_sel: &'static str,
         rail_bounds: gpui::Bounds<gpui::Pixels>,
         expected_overlaps: usize,
         context: &str| {
            let scaled_rail = rail_bounds.scale(scale);
            let border_layers = visual.rendered_quad_paint_layers(header_sel, true);
            let rail_layers = visual.rendered_quad_paint_layers(rail_sel, false);
            assert!(!rail_layers.is_empty(), "{context}: rail did not paint");
            let intersecting: Vec<_> = border_layers
                .into_iter()
                .filter(|(_, mask)| !mask.intersect(&scaled_rail).is_empty())
                .collect();
            assert_eq!(
                intersecting.len(),
                expected_overlaps,
                "{context}: unexpected intersecting header border count: {intersecting:?}"
            );
            for (border_order, mask) in intersecting {
                assert!(
                    rail_layers[0].0 > border_order,
                    "{context}: rail {:?} must paint after overlapping header border {:?} ({mask:?})",
                    rail_layers[0].0,
                    border_order
                );
            }
        };
    assert_paints_over_header_borders(
        &mut visual,
        selector("arrangement-track-header", group.value()),
        selector("track-color-strip", group.value()),
        group_cap,
        1,
        "expanded group cap crosses bottom border",
    );
    assert_paints_over_header_borders(
        &mut visual,
        selector("arrangement-track-header", child.value()),
        child_rail_selector,
        child_rail,
        1,
        "last child rail crosses top border only",
    );
}

#[gpui::test]
fn group_head_counter_badge_renders_circle_on_right_and_respects_section_focus(
    cx: &mut TestAppContext,
) {
    let (_environment, mut visual, editor, tracks) = setup(cx);
    // Add a third track so we have three ordinary tracks across nested groups.
    edit(
        &editor,
        &mut visual,
        Command::from(hex_project::TrackCommand::AddTrack {
            name: "third".into(),
        }),
    );
    let third = editor.read_with(&visual, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .tracks()
            .last()
            .unwrap()
            .id()
    });
    // Place clips so section 0 (beats 0..4) covers only tracks[0], while tracks[1]
    // and third sit later in the arrangement (beats 8..12).
    // Clear any fixture clips on tracks[1] first by removing all its clips if present.
    let existing_t1_clips: Vec<_> = editor.read_with(&visual, |view, _| {
        let track = view
            .state
            .as_ref()
            .unwrap()
            .project
            .track(tracks[1])
            .unwrap();
        track
            .clips()
            .iter()
            .map(|c| c.id())
            .chain(track.midi_clips().iter().map(|c| c.id()))
            .collect()
    });
    for clip in existing_t1_clips {
        edit(
            &editor,
            &mut visual,
            Command::from(hex_project::ClipCommand::RemoveClip(clip)),
        );
    }
    edit(
        &editor,
        &mut visual,
        Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track: tracks[0],
            start: hex_project::BeatTime::from_quarters(0).unwrap(),
            length: hex_project::BeatTime::from_quarters(4).unwrap(),
        }),
    );
    edit(
        &editor,
        &mut visual,
        Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track: tracks[1],
            start: hex_project::BeatTime::from_quarters(8).unwrap(),
            length: hex_project::BeatTime::from_quarters(4).unwrap(),
        }),
    );
    edit(
        &editor,
        &mut visual,
        Command::from(hex_project::MidiCommand::PlaceMidiClip {
            track: third,
            start: hex_project::BeatTime::from_quarters(8).unwrap(),
            length: hex_project::BeatTime::from_quarters(4).unwrap(),
        }),
    );

    // Group tracks[0] and tracks[1] in `inner`, then group `[inner, third]` in `outer`.
    edit(
        &editor,
        &mut visual,
        Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: hex_project::TrackSelectionIds::new(&[tracks[0], tracks[1]]).unwrap(),
            name: "inner".into(),
        }),
    );
    let inner = editor.read_with(&visual, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .tracks()
            .iter()
            .find(|track| track.is_group())
            .unwrap()
            .id()
    });
    edit(
        &editor,
        &mut visual,
        Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: hex_project::TrackSelectionIds::new(&[inner, third]).unwrap(),
            name: "very long outer drum bus group name".into(),
        }),
    );
    let outer = editor.read_with(&visual, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .tracks()
            .iter()
            .find(|track| track.is_group() && track.id() != inner)
            .unwrap()
            .id()
    });
    let existing_sections: Vec<_> = editor.read_with(&visual, |view, _| {
        view.state
            .as_ref()
            .unwrap()
            .project
            .arrangement_sections()
            .iter()
            .map(|section| section.id())
            .collect()
    });
    for id in existing_sections {
        editor.update(&mut visual, |view, _| {
            assert!(view.enqueue(Request::EditArrangementSection {
                project_generation: view.project_generation,
                revision: view.state.as_ref().unwrap().revision,
                command: Command::from(hex_project::SectionCommand::RemoveArrangementSection(id)),
            }));
        });
        clip_drag_ui_test::pump_move(&editor, &mut visual);
    }
    editor.update(&mut visual, |view, _| {
        assert!(view.enqueue(Request::EditArrangementSection {
            project_generation: view.project_generation,
            revision: view.state.as_ref().unwrap().revision,
            command: Command::from(hex_project::SectionCommand::AddArrangementSection {
                name: "intro".into(),
                color: hex_project::ElementColor::Cyan,
                start: hex_project::BeatTime::from_quarters(0).unwrap(),
                end: hex_project::BeatTime::from_quarters(4).unwrap(),
            }),
        }));
    });
    clip_drag_ui_test::pump_move(&editor, &mut visual);
    editor.update(&mut visual, |view, cx| {
        view.timeline_nav.section_autoplay = false;
        view.tracks
            .scroll
            .scroll_to_item(0, gpui::ScrollStrategy::Top);
        cx.notify();
    });
    visual.run_until_parked();

    let count_value_sel = |id: TrackId, count: usize| -> &'static str {
        Box::leak(format!("group-track-count-value-{}-{count}", id.value()).into_boxed_str())
    };
    let expected_badge_bg: gpui::Background =
        gpui::rgb(theme::color_in(&visual, theme::PaletteRole::Background)).into();

    // Non-group tracks never render a group track-count badge.
    for leaf in [tracks[0], tracks[1], third] {
        assert!(
            visual
                .debug_bounds(selector("group-track-count", leaf.value()))
                .is_none()
        );
    }

    // Both group heads render circular 14x14 badges aligned to the right of their
    // name rows with accurate unfiltered counts: outer = 3, inner = 2.
    for (group, expected_count) in [(outer, 3usize), (inner, 2usize)] {
        let badge = bounds(&mut visual, "group-track-count", group.value());
        let name = bounds(&mut visual, "track-name", group.value());
        assert_eq!(
            badge.size.width,
            px(crate::editor::track_header::GROUP_COUNT_BADGE_DIAMETER)
        );
        assert_eq!(
            badge.size.height,
            px(crate::editor::track_header::GROUP_COUNT_BADGE_DIAMETER)
        );
        assert_eq!(badge.right(), name.right());
        assert!(badge.top() >= name.top() && badge.bottom() <= name.bottom());
        assert_eq!(
            visual.rendered_background(selector("group-track-count", group.value())),
            Some(expected_badge_bg)
        );
        assert!(
            visual
                .debug_bounds(count_value_sel(group, expected_count))
                .is_some(),
            "group {group:?} should display {expected_count}"
        );
    }

    // Enabling section focus on `intro` hides tracks[1] and third, invalidating
    // TrackHeaderCache and updating both outer and inner badges to 1.
    let outer_epoch_before =
        editor.read_with(&visual, |view, cx| view.track_header_epoch(outer, cx));
    let section_header = bounds(&mut visual, "arrangement-section-header", 0);
    let section_click = point(
        section_header.left() + section_header.size.width * 0.75,
        section_header.center().y,
    );
    visual.simulate_mouse_down(section_click, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    visual.simulate_mouse_up(section_click, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    editor.update(&mut visual, |view, cx| {
        view.timeline_nav.arrangement_focus.projection.enabled = true;
        view.reconcile_arrangement_focus();
        cx.notify();
    });
    visual.run_until_parked();
    let outer_epoch_after =
        editor.read_with(&visual, |view, cx| view.track_header_epoch(outer, cx));
    assert_ne!(
        outer_epoch_before, outer_epoch_after,
        "section focus count change must invalidate cached group header"
    );
    assert!(visual.debug_bounds(count_value_sel(outer, 1)).is_some());
    assert!(visual.debug_bounds(count_value_sel(inner, 1)).is_some());
    assert!(visual.debug_bounds(count_value_sel(outer, 3)).is_none());
    assert!(visual.debug_bounds(count_value_sel(inner, 2)).is_none());

    // Folding outer under section focus preserves the section-focused count (1).
    let fold = bounds(&mut visual, "group-fold", outer.value()).center();
    visual.simulate_click(fold, Modifiers::default());
    visual.run_until_parked();
    assert!(visual.debug_bounds(count_value_sel(outer, 1)).is_some());

    // Disabling section focus while still folded restores the full count (3).
    editor.update(&mut visual, |view, cx| {
        view.timeline_nav.arrangement_focus.projection.enabled = false;
        view.reconcile_arrangement_focus();
        cx.notify();
    });
    visual.run_until_parked();
    assert!(visual.debug_bounds(count_value_sel(outer, 3)).is_some());

    // Compact 22px row height keeps the badge cleanly bounded inside the name row.
    let header = bounds(&mut visual, "arrangement-track-header", outer.value());
    let start = bounds(&mut visual, "track-height-resize", outer.value()).center();
    let end = start + point(px(0.0), px(22.0 - f32::from(header.size.height)));
    visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
    visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    visual.run_until_parked();
    let compact_header = bounds(&mut visual, "arrangement-track-header", outer.value());
    let compact_name = bounds(&mut visual, "track-name", outer.value());
    let compact_badge = bounds(&mut visual, "group-track-count", outer.value());
    assert_eq!(compact_header.size.height, px(22.0));
    assert_eq!(compact_badge.right(), compact_name.right());
    assert!(compact_badge.top() >= compact_name.top());
    assert!(compact_badge.bottom() <= compact_name.bottom());
}

#[gpui::test]
fn group_track_count_limit_edits_via_double_click_and_warns_visually_when_exceeded(
    cx: &mut TestAppContext,
) {
    let (_environment, mut visual, editor, tracks) = setup(cx);
    let double_click = |visual: &mut VisualTestContext, pos: gpui::Point<Pixels>| {
        visual.simulate_click(pos, Modifiers::default());
        visual.run_until_parked();
        visual.simulate_event(gpui::MouseDownEvent {
            position: pos,
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 2,
            first_mouse: false,
        });
        visual.simulate_event(gpui::MouseUpEvent {
            position: pos,
            modifiers: Modifiers::default(),
            button: MouseButton::Left,
            click_count: 2,
        });
        visual.run_until_parked();
    };

    // Group the two initial tracks (count = 2) and add an extra ungrouped track to move in later.
    edit(
        &editor,
        &mut visual,
        Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: hex_project::TrackSelectionIds::new(&[tracks[0], tracks[1]]).unwrap(),
            name: "drums".into(),
        }),
    );
    edit(
        &editor,
        &mut visual,
        Command::from(hex_project::TrackCommand::AddTrack {
            name: "extra".into(),
        }),
    );
    editor.update(&mut visual, |view, cx| {
        view.tracks
            .scroll
            .scroll_to_item(0, gpui::ScrollStrategy::Top);
        cx.notify();
    });
    visual.run_until_parked();

    let (group, extra) = editor.read_with(&visual, |view, _| {
        let project = &view.state.as_ref().unwrap().project;
        let group = project.tracks().iter().find(|t| t.is_group()).unwrap().id();
        let extra = project
            .tracks()
            .iter()
            .find(|t| t.name() == "extra")
            .unwrap()
            .id();
        (group, extra)
    });

    let normal_bg: gpui::Background =
        gpui::rgb(theme::color_in(&visual, theme::PaletteRole::Background)).into();
    let error_bg: gpui::Background =
        gpui::rgb(theme::color_in(&visual, theme::PaletteRole::Error)).into();
    assert_ne!(normal_bg, error_bg);

    // Initially no limit: badge has normal background.
    assert_eq!(
        visual.rendered_background(selector("group-track-count", group.value())),
        Some(normal_bg)
    );

    // Double-clicking the group track count circle opens the inline limit editor.
    let badge_center = bounds(&mut visual, "group-track-count", group.value()).center();
    double_click(&mut visual, badge_center);
    assert!(
        visual
            .debug_bounds(selector("group-track-limit-input", group.value()))
            .is_some()
    );
    assert!(visual.debug_bounds("group-track-limit-input").is_some());

    // Enter limit = 2 and press Enter: exact count == limit stays normal (not red).
    visual.simulate_input("2");
    visual.simulate_keystrokes("enter");
    clip_drag_ui_test::pump_move(&editor, &mut visual);
    assert!(
        visual
            .debug_bounds(selector("group-track-limit-input", group.value()))
            .is_none()
    );
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.state
                .as_ref()
                .unwrap()
                .project
                .track(group)
                .unwrap()
                .group_track_limit(),
            Some(2)
        );
    });
    assert_eq!(
        visual.rendered_background(selector("group-track-count", group.value())),
        Some(normal_bg)
    );

    // Moving a 3rd track into the group is NOT blocked (visual-only) and turns the badge red.
    edit(
        &editor,
        &mut visual,
        Command::from(hex_project::TrackCommand::ReparentTracks {
            tracks: hex_project::TrackSelectionIds::new(&[extra]).unwrap(),
            destination: hex_project::TrackDestination {
                parent_group: Some(group),
                before: None,
            },
        }),
    );
    assert_eq!(
        visual.rendered_background(selector("group-track-count", group.value())),
        Some(error_bg)
    );

    // Double-clicking the red badge and pressing Escape cancels without changing the limit.
    let red_badge_center = bounds(&mut visual, "group-track-count", group.value()).center();
    double_click(&mut visual, red_badge_center);
    assert!(
        visual
            .debug_bounds(selector("group-track-limit-input", group.value()))
            .is_some()
    );
    visual.simulate_input("999");
    visual.simulate_keystrokes("escape");
    visual.run_until_parked();
    assert!(
        visual
            .debug_bounds(selector("group-track-limit-input", group.value()))
            .is_none()
    );
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.state
                .as_ref()
                .unwrap()
                .project
                .track(group)
                .unwrap()
                .group_track_limit(),
            Some(2)
        );
    });
    assert_eq!(
        visual.rendered_background(selector("group-track-count", group.value())),
        Some(error_bg)
    );

    // Double-clicking again and entering 0 clears the limit and restores the normal badge.
    let red_badge_center = bounds(&mut visual, "group-track-count", group.value()).center();
    double_click(&mut visual, red_badge_center);
    visual.simulate_input("0");
    visual.simulate_keystrokes("enter");
    clip_drag_ui_test::pump_move(&editor, &mut visual);
    editor.read_with(&visual, |view, _| {
        assert_eq!(
            view.state
                .as_ref()
                .unwrap()
                .project
                .track(group)
                .unwrap()
                .group_track_limit(),
            None
        );
    });
    assert_eq!(
        visual.rendered_background(selector("group-track-count", group.value())),
        Some(normal_bg)
    );
}
