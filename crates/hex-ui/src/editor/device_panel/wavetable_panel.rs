//! Native wavetable editor. The stack is a second hit target for the mounted
//! position dial. Both read the same acknowledged or in-flight parameter value.
use super::*;
use crate::{device_composition, theme::PaletteRole};
use gpui::{PathBuilder, canvas, point, relative};
use hex_devices::wavetable as wt;
use hex_lattice_contract::ParameterId;
use numeric_display::NumericDisplayCodec as Codec;
use std::sync::OnceLock;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Page {
    Oscillators,
    Filters,
    Envelopes,
    Matrix,
    Voices,
}

pub(super) fn width(view: &EditorView, device: DeviceId) -> f32 {
    if view.device_panel.expanded_wavetable == Some(device) {
        1320.
    } else {
        1130.
    }
}

pub(super) fn render_body(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    device: &hex_project::Device,
    model: &NativeDeviceView,
) -> Stateful<Div> {
    let theme = theme::ActiveTheme::get(cx);
    let id = device.id();
    let expanded = view.device_panel.expanded_wavetable == Some(id);
    let page = view
        .device_panel
        .wavetable_page
        .filter(|p| p.0 == id)
        .map_or(Page::Oscillators, |p| p.1);
    let filters = page == Page::Filters;
    let accent = theme::color_in(theme, PaletteRole::WarmAccent);
    let wave = theme::color_in(theme, PaletteRole::Waveform);
    let muted = theme::color_in(theme, PaletteRole::Muted);
    let mut rail = div()
        .flex()
        .flex_col()
        .gap(px(4.))
        .h_full()
        .w(px(76.))
        .flex_shrink_0();
    for (target, label, tag) in [
        (Page::Oscillators, "osc", "wavetable-osc-tab"),
        (Page::Filters, "filters", "wavetable-filter-tab"),
        (Page::Envelopes, "env", "wavetable-env-tab"),
        (Page::Matrix, "matrix", "wavetable-matrix-tab"),
        (Page::Voices, "voices", "wavetable-voice-tab"),
    ] {
        let active = page == target;
        rail = rail.child(
            div()
                .id((tag, id.value()))
                .debug_selector(move || tag.into())
                .cursor_pointer()
                .px(px(6.))
                .py(px(3.))
                .text_size(px(11.))
                .text_color(rgb(if active { accent } else { muted }))
                .child(theme::text(if active {
                    format!("• {label}")
                } else {
                    format!("  {label}")
                }))
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.device_panel.wavetable_page = Some((id, target));
                    cx.notify();
                })),
        );
    }

    let switch = div()
        .id(("wavetable-expand", id.value()))
        .debug_selector(|| "wavetable-expand".into())
        .cursor_pointer()
        .text_size(px(10.))
        .text_color(rgb(accent))
        .px(px(4.))
        .child(theme::text(if expanded { "compact" } else { "expand" }))
        .on_click(cx.listener(move |view, _, _, cx| {
            view.device_panel.expanded_wavetable = (!expanded).then_some(id);
            cx.notify();
        }));
    rail = rail.child(div().flex_1()).child(switch);
    let rate = view
        .state
        .as_ref()
        .map_or(48000, |s| s.project.sample_rate());
    let authored = wt::WavetableState::from_native(device.state());
    let source = authored.as_ref().map(|s| s.source);
    let imported = matches!(source, Ok(wt::WavetableSource::Sample(_)));
    let mut value = |parameter| {
        model
            .parameters
            .iter()
            .find(|p| p.descriptor.id == parameter)
            .and_then(|p| {
                match effective_parameter_value(
                    view,
                    ParameterKey {
                        device: id,
                        parameter,
                    },
                    p.value,
                ) {
                    ParameterValue::Float(v) if v.is_finite() => Some(v),
                    ParameterValue::Choice(v) => Some(v as f32),
                    _ => None,
                }
            })
            .unwrap_or_default()
    };
    let position = value(wt::TABLE_POSITION).clamp(0., 1.);
    let position_b = value(wt::B_POSITION).clamp(0., 1.);
    let envelopes = wt::ENVELOPES.map(|[a, d, s, r, c, l]| {
        let [a, d, s, r, c, l] = [a, d, s, r, c, l].map(&mut value);
        let frames = |v: f32| (f64::from(v) * f64::from(rate)).round() as u64;
        wt::Envelope {
            attack: frames(a),
            decay: frames(d),
            sustain: f64::from(s),
            release: frames(r),
            curve: f64::from(c),
            looping: l == 1.,
        }
    });
    let mut shape = |bank, mode, amount| Scope {
        bank: value(bank) as usize,
        warp: wt::Warp {
            mode: value(mode) as u32,
            amount: f64::from(value(amount)),
        },
        expanded,
    };
    let shape_a = shape(wt::A_BANK, wt::A_WARP, wt::A_AMOUNT);
    let shape_b = shape(wt::B_BANK, wt::B_WARP, wt::B_AMOUNT);
    let sample_a = imported && value(wt::A_SOURCE) != 0.;
    let sample_b = imported && value(wt::B_SOURCE) != 0.;
    let linked = value(wt::LINK) == 1.;
    let cutoff_b = if linked { wt::F1_CUTOFF } else { wt::F2_CUTOFF };
    let inline_filters = expanded && page == Page::Oscillators;
    let responses = (filters || inline_filters).then(|| {
        let mut response = |mode, cutoff, res, slope| {
            let hz = value(cutoff);
            (
                wt::Filter::new(
                    rate,
                    value(mode) as u32,
                    hz,
                    value(res),
                    value(slope) as u32,
                    0.,
                ),
                hz,
            )
        };
        [
            response(wt::F1_MODE, wt::F1_CUTOFF, wt::F1_RES, wt::F1_SLOPE),
            response(wt::F2_MODE, cutoff_b, wt::F2_RES, wt::F2_SLOPE),
        ]
    });
    let lfo_views = wt::LFOS.map(|[shape, _, sync, phase, _]| {
        (
            value(shape) as u32,
            value(sync) != 0.,
            f64::from(value(phase)),
        )
    });
    let voicing = (page == Page::Voices).then(|| {
        let mode = value(wt::UNISON) as u32;
        let mono = value(wt::VOICE_MODE) == 1.;
        let lanes = wt::stack(
            mode,
            value(wt::STACK_COUNT) as usize + 2,
            f64::from(value(wt::DETUNE)),
            f64::from(value(wt::WIDTH)),
        );
        (mono, mode, lanes)
    });
    let identity = DeviceControlIdentity {
        class: NativeDeviceClass::Instrument,
        type_id: model.type_id,
    };
    let mut control = |parameter, label, presentation, codec| {
        model
            .parameters
            .iter()
            .find(|p| p.descriptor.id == parameter)
            .map(|p| {
                parameter_control_with_presentation(
                    view,
                    cx,
                    id,
                    identity,
                    p,
                    presentation,
                    ControlText {
                        label: Some(label),
                        codec,
                    },
                )
            })
            .unwrap_or_else(|| div().child(theme::text("unavailable")))
    };
    let dial = ControlPresentation::CompactDial;
    let heading = |name: &'static str| {
        div()
            .text_size(px(10.))
            .text_color(rgb(muted))
            .child(theme::text(name))
    };
    let row = || {
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(4.))
            .flex_shrink_0()
    };
    let sub = control(wt::SUB_LEVEL, "sub", dial, Some(Codec::Percent));
    let gain = control(wt::GAIN, "gain", dial, Some(Codec::AmplitudeDb));
    let interpolation = control(
        wt::INTERPOLATION,
        "quality",
        ControlPresentation::CompactWideSelector,
        None,
    );
    let voices = control(
        wt::VOICE_LIMIT,
        "voices",
        ControlPresentation::InlineValue,
        None,
    );
    let output = div()
        .flex()
        .flex_col()
        .h_full()
        .items_center()
        .justify_between()
        .child(sub)
        .child(gain)
        .child(heading("voices"))
        .child(voices);

    let output = device_composition::dense_rail(theme, output)
        .w(px(82.))
        .flex_shrink_0();
    let mut body = device_composition::body(theme)
        .gap(px(5.))
        .py(px(3.))
        .id(ElementId::Name(
            format!("device-body-{}", id.value()).into(),
        ))
        .debug_selector(move || format!("device-body-{}", id.value()))
        .child(
            device_composition::dense_rail(theme, rail)
                .w(px(84.))
                .flex_shrink_0(),
        );
    if let Some((mono, style, (lanes, count))) = voicing {
        let menu = ControlPresentation::CompactWideSelector;
        let mut settings = div()
            .flex()
            .flex_col()
            .h_full()
            .justify_between()
            .child(
                row()
                    .child(heading("mode"))
                    .child(control(wt::VOICE_MODE, "mode", menu, None)),
            )
            .child(
                row()
                    .child(heading("unison"))
                    .child(control(wt::UNISON, "unison", menu, None)),
            );
        if style != 0 {
            settings = settings.child(row().child(heading("stack voices")).child(control(
                wt::STACK_COUNT,
                "voices",
                menu,
                None,
            )));
        }
        let mut dials = row();
        if mono {
            dials = dials.child(control(wt::GLIDE, "glide", dial, Some(Codec::Seconds)));
        }
        if style != 0 {
            dials = dials
                .child(control(wt::DETUNE, "detune", dial, Some(Codec::Percent)))
                .child(control(wt::WIDTH, "width", dial, Some(Codec::Percent)));
        }
        let title = row()
            .child(heading(if mono { "last held note" } else { "polyphonic" }))
            .child(heading("stereo spread"));
        let plot = div()
            .size_full()
            .debug_selector(|| "wavetable-spread".into())
            .child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        let at = |x: f32, y: f32| {
                            point(
                                bounds.origin.x + bounds.size.width * x,
                                bounds.origin.y + bounds.size.height * y,
                            )
                        };
                        let mut grid = PathBuilder::stroke(px(1.));
                        for x in [0.06, 0.28, 0.5, 0.72, 0.94] {
                            grid.move_to(at(x, 0.06));
                            grid.line_to(at(x, 0.94));
                        }
                        grid.move_to(at(0.06, 0.5));
                        grid.line_to(at(0.94, 0.5));
                        if let Ok(path) = grid.build() {
                            window.paint_path(path, gpui::Hsla::from(rgb(wave)).opacity(0.32));
                        }
                        let extent = if style >= 3 { 13. } else { 1.4 };
                        for lane in &lanes[..count] {
                            let x = 0.5 + lane.pan as f32 * 0.44;
                            let y = 0.5 - 0.42 * (12. * lane.ratio.log2() as f32 / extent);
                            let mut line = PathBuilder::stroke(px(1.5));
                            line.move_to(at(0.5, 0.5));
                            line.line_to(at(x, y));
                            if let Ok(path) = line.build() {
                                window.paint_path(path, rgb(accent));
                            }
                            let pos = at(x, y);
                            window.paint_quad(
                                gpui::fill(
                                    Bounds::new(
                                        point(pos.x - px(4.), pos.y - px(4.)),
                                        gpui::size(px(8.), px(8.)),
                                    ),
                                    rgb(accent),
                                )
                                .corner_radii(px(4.)),
                            );
                        }
                    },
                )
                .size_full(),
            );
        let axis = row()
            .child(heading("left"))
            .child(heading("pitch offset"))
            .child(heading("right"));
        return body
            .child(
                device_composition::dense_rail(theme, settings.child(dials))
                    .w(px(250.))
                    .flex_shrink_0(),
            )
            .child(device_composition::plot_column(theme, title, plot, axis))
            .child(output);
    }
    if page == Page::Matrix {
        let mut matrix = div().flex().flex_col().h_full().justify_between();
        for (i, [source, target, depth]) in wt::ROUTES.iter().copied().enumerate() {
            matrix = matrix.child(
                row()
                    .debug_selector(move || format!("wavetable-route-{}", i + 1))
                    .child(
                        div()
                            .text_size(px(10.))
                            .text_color(rgb(muted))
                            .child(theme::text(format!("{:02}", i + 1))),
                    )
                    .child(control(
                        source,
                        "source",
                        ControlPresentation::CompactWideSelector,
                        None,
                    ))
                    .child(heading("→"))
                    .child(control(
                        target,
                        "target",
                        ControlPresentation::CompactWideSelector,
                        None,
                    ))
                    .child(control(
                        depth,
                        "depth",
                        ControlPresentation::InlineValue,
                        Some(Codec::Percent),
                    )),
            );
        }
        body = body.child(
            device_composition::dense_rail(theme, matrix)
                .w(px(360.))
                .flex_shrink_0(),
        );
        for (i, [shape, rate, sync, phase, fade]) in wt::LFOS.iter().copied().enumerate() {
            let (waveform, synced, offset) = lfo_views[i];
            let title = row()
                .child(heading(if i == 0 { "lfo 1" } else { "lfo 2" }))
                .child(control(
                    shape,
                    "shape",
                    ControlPresentation::CompactWideSelector,
                    None,
                ))
                .child(control(
                    sync,
                    "sync",
                    ControlPresentation::CompactSelector,
                    None,
                ));
            let small = ControlPresentation::MicroDial;
            let controls = row()
                .child(if synced {
                    heading("sync")
                } else {
                    control(rate, "rate", small, Some(Codec::Hertz))
                })
                .child(control(phase, "phase", small, Some(Codec::Percent)))
                .child(control(fade, "fade", small, Some(Codec::Seconds)));
            let color = if i == 0 {
                accent
            } else {
                theme::color_in(theme, PaletteRole::Primary)
            };
            let graph = div()
                .size_full()
                .debug_selector(move || format!("wavetable-lfo-{}", i + 1))
                .child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, _, window, _| {
                            let mut path = PathBuilder::stroke(px(1.6));
                            for n in 0..=256 {
                                let t = n as f32 / 256.;
                                let y = wt::lfo_wave(
                                    waveform,
                                    offset + f64::from(t) * if waveform == 5 { 8. } else { 2. },
                                );
                                let at = point(
                                    bounds.origin.x + bounds.size.width * t,
                                    bounds.origin.y + bounds.size.height * (0.5 - 0.42 * y as f32),
                                );
                                if n == 0 {
                                    path.move_to(at)
                                } else {
                                    path.line_to(at)
                                }
                            }
                            if let Ok(path) = path.build() {
                                window.paint_path(path, rgb(color));
                            }
                        },
                    )
                    .size_full(),
                );
            body = body.child(device_composition::plot_column(
                theme, title, graph, controls,
            ));
        }
        return body.child(output);
    }
    if page == Page::Envelopes {
        for (i, (name, tag)) in [
            ("amplitude", "wavetable-amp"),
            ("env 2 · scan", "wavetable-env2"),
            ("env 3 · cutoff", "wavetable-env3"),
        ]
        .into_iter()
        .enumerate()
        {
            let [a, d, s, r, c, l] = wt::ENVELOPES[i];
            let mut title = row().child(heading(name)).child(control(
                l,
                "loop",
                ControlPresentation::CompactSelector,
                None,
            ));
            if i > 0 {
                title = title.child(heading("depth")).child(control(
                    if i == 1 {
                        wt::SCAN_DEPTH
                    } else {
                        wt::FILTER_DEPTH
                    },
                    "depth",
                    ControlPresentation::InlineValue,
                    Some(Codec::Percent),
                ));
            }
            let small = ControlPresentation::MicroDial;
            let controls = row()
                .child(control(a, "attack", small, Some(Codec::Seconds)))
                .child(control(d, "decay", small, Some(Codec::Seconds)))
                .child(control(s, "sustain", small, Some(Codec::Percent)))
                .child(control(r, "release", small, Some(Codec::Seconds)))
                .child(control(c, "curve", small, Some(Codec::Percent)));
            let color = if i == 1 {
                theme::color_in(theme, PaletteRole::Primary)
            } else {
                accent
            };
            body = body.child(device_composition::plot_column(
                theme,
                title,
                contour(envelopes[i], color, tag),
                controls,
            ));
        }
        return body.child(output);
    }
    let ((header_a, controls_a), (header_b, controls_b)) = if filters {
        let mut section = |name: &'static str,
                           [mode, cutoff, res, slope, drive]: [ParameterId; 5],
                           linked_cutoff| {
            let title = div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(4.))
                .text_size(px(10.))
                .text_color(rgb(theme::color_in(theme, PaletteRole::Muted)))
                .child(theme::text(name))
                .child(control(
                    mode,
                    "mode",
                    ControlPresentation::CompactWideSelector,
                    None,
                ))
                .child(control(
                    slope,
                    "slope",
                    ControlPresentation::CompactSelector,
                    None,
                ));
            let frequency = if linked_cutoff {
                div()
                    .text_size(px(10.))
                    .text_color(rgb(theme::color_in(theme, PaletteRole::Muted)))
                    .child(theme::text("linked to 1"))
            } else {
                control(cutoff, "cutoff", dial, Some(Codec::Hertz))
            };
            let mut controls = vec![
                frequency,
                control(res, "res", dial, Some(Codec::Percent)),
                control(drive, "drive", dial, Some(Codec::Percent)),
            ];
            controls.push(if mode == wt::F1_MODE {
                control(
                    wt::ROUTING,
                    "routing",
                    ControlPresentation::CompactWideSelector,
                    None,
                )
            } else {
                control(wt::LINK, "link", ControlPresentation::CompactSelector, None)
            });
            (title, controls)
        };
        (
            section(
                "filter 1",
                [
                    wt::F1_MODE,
                    wt::F1_CUTOFF,
                    wt::F1_RES,
                    wt::F1_SLOPE,
                    wt::F1_DRIVE,
                ],
                false,
            ),
            section(
                "filter 2",
                [
                    wt::F2_MODE,
                    wt::F2_CUTOFF,
                    wt::F2_RES,
                    wt::F2_SLOPE,
                    wt::F2_DRIVE,
                ],
                linked,
            ),
        )
    } else {
        let mut oscillator_controls = |[scan, coarse, fine, pan, level, amount]: [ParameterId;
                                           6]| {
            let small = ControlPresentation::MicroDial;
            [
                control(scan, "position", small, Some(Codec::Percent)),
                control(coarse, "coarse", small, None),
                control(fine, "fine", small, None),
                control(pan, "pan", small, Some(Codec::Balance)),
                control(level, "level", small, Some(Codec::Percent)),
                control(amount, "warp", small, Some(Codec::Percent)),
            ]
        };
        let controls_a = oscillator_controls([
            wt::TABLE_POSITION,
            wt::A_COARSE,
            wt::A_FINE,
            wt::A_PAN,
            wt::A_LEVEL,
            wt::A_AMOUNT,
        ]);
        let controls_b = oscillator_controls([
            wt::B_POSITION,
            wt::B_COARSE,
            wt::B_FINE,
            wt::B_PAN,
            wt::B_LEVEL,
            wt::B_AMOUNT,
        ]);
        let mut header = |name, bank, mode, bank_tag: &'static str, warp_tag: &'static str| {
            let (input, sample, tag) = if bank == wt::A_BANK {
                (wt::A_SOURCE, sample_a, "wavetable-source-a")
            } else {
                (wt::B_SOURCE, sample_b, "wavetable-source-b")
            };
            let selector = imported.then(|| {
                control(input, "source", ControlPresentation::CompactSelector, None)
                    .debug_selector(move || tag.into())
            });
            let bank = match source {
                Ok(wt::WavetableSource::Sample(_)) if sample => div().flex_1(),
                Ok(wt::WavetableSource::BasicShapes | wt::WavetableSource::Sample(_)) => {
                    control(bank, "bank", ControlPresentation::CompactWideSelector, None)
                        .debug_selector(move || bank_tag.into())
                }
                Ok(wt::WavetableSource::Asset(_)) => div().child(theme::text("sample table")),
                _ => div().child(theme::text("empty table")),
            };
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(4.))
                .text_size(px(10.))
                .text_color(rgb(theme::color_in(theme, PaletteRole::Muted)))
                .child(theme::text(name))
                .children(selector)
                .child(bank)
                .child(
                    control(mode, "warp", ControlPresentation::CompactSelector, None)
                        .debug_selector(move || warp_tag.into()),
                )
        };
        let header_a = header(
            "osc a",
            wt::A_BANK,
            wt::A_WARP,
            "wavetable-bank-a",
            "wavetable-warp-a",
        );
        let header_b = header(
            "osc b",
            wt::B_BANK,
            wt::B_WARP,
            "wavetable-bank-b",
            "wavetable-warp-b",
        );
        ((header_a, controls_a.into()), (header_b, controls_b.into()))
    };
    let attack_dial = control(wt::ATTACK, "attack", dial, Some(Codec::Seconds));
    let release_dial = control(wt::RELEASE, "release", dial, Some(Codec::Seconds));
    let inline_headers = inline_filters.then(|| {
        [
            ("f1", wt::F1_MODE, wt::F1_CUTOFF),
            ("f2", wt::F2_MODE, cutoff_b),
        ]
        .map(|(name, mode, cutoff)| {
            let mode_control = control(mode, "mode", ControlPresentation::CompactSelector, None);
            let frequency = if mode == wt::F2_MODE && linked {
                heading("linked")
            } else {
                control(
                    cutoff,
                    "cutoff",
                    ControlPresentation::MicroDial,
                    Some(Codec::Hertz),
                )
            };
            row()
                .child(heading(name))
                .child(mode_control)
                .child(frequency)
        })
    });
    let drag = |mut graph: Div, parameter| {
        if let Some(ParameterControl::Float { entity, .. }) =
            view.device_panel.controls.get(&ParameterKey {
                device: id,
                parameter,
            })
        {
            let entity = entity.clone();
            graph = graph.cursor(gpui::CursorStyle::ResizeUpDown).on_mouse_down(
                MouseButton::Left,
                move |event, window, cx| {
                    entity.update(cx, |control, cx| {
                        control.control_mouse_down(event, window, cx)
                    });
                },
            );
        }
        graph
    };
    let make_graph = |parameter,
                      position: f32,
                      selector: &'static str,
                      marker: &'static str,
                      accent,
                      scope: Scope| {
        let mut graph = div()
            .flex_1()
            .min_h_0()
            .relative()
            .overflow_hidden()
            .debug_selector(move || selector.into());
        let (sample, tag) = if parameter == wt::TABLE_POSITION {
            (sample_a, "wavetable-sample-a")
        } else {
            (sample_b, "wavetable-sample-b")
        };
        if sample {
            graph = graph.child(sample_graph(
                view,
                device,
                authored.as_ref().map_or(0, |s| s.frame_size),
                position,
                tag,
            ));
        } else if imported || matches!(source, Ok(wt::WavetableSource::BasicShapes)) {
            graph = graph
                .child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, _, window, _| {
                            paint_stack(bounds, window, position, scope, wave, accent);
                        },
                    )
                    .size_full(),
                )
                .child(
                    div()
                        .absolute()
                        .left(relative(0.035 + 0.15 * position))
                        .top(relative(0.76 - 0.52 * position))
                        .ml(px(-2.5))
                        .mt(px(-2.5))
                        .size(px(5.))
                        .child(
                            canvas(
                                |_, _, _| (),
                                move |bounds, _, window, _| {
                                    window.paint_quad(
                                        gpui::fill(bounds, rgb(accent)).corner_radii(px(2.5)),
                                    );
                                },
                            )
                            .size_full(),
                        )
                        .debug_selector(move || marker.into()),
                );
        } else {
            graph = graph
                .flex()
                .items_center()
                .justify_center()
                .text_xs()
                .text_color(rgb(muted))
                .child(theme::text(
                    if matches!(source, Ok(wt::WavetableSource::Asset(_))) {
                        "sample preview unavailable"
                    } else {
                        "no waveform loaded"
                    },
                ));
        }
        drag(graph, parameter)
    };
    let plot = |parameter, (filter, hz): (wt::Filter, f32), selector: &'static str, color| {
        drag(
            div()
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .debug_selector(move || selector.into())
                .child(
                    canvas(
                        |_, _, _| (),
                        move |bounds, _, window, _| {
                            paint_response(bounds, window, filter, hz, color, wave);
                        },
                    )
                    .size_full(),
                ),
            parameter,
        )
    };
    let secondary = theme::color_in(theme, PaletteRole::Primary);
    let inline = inline_headers
        .zip(responses)
        .map(|([first, second], [a, b])| {
            div()
                .flex()
                .flex_col()
                .h_full()
                .w(px(160.))
                .flex_shrink_0()
                .gap(px(3.))
                .child(first)
                .child(device_composition::plot(
                    theme,
                    plot(wt::F1_CUTOFF, a, "wavetable-inline-filter-1", accent),
                ))
                .child(second)
                .child(device_composition::plot(
                    theme,
                    plot(cutoff_b, b, "wavetable-inline-filter-2", secondary),
                ))
        });
    let (graph_a, graph_b) = if let Some([a, b]) = responses.filter(|_| filters) {
        (
            plot(wt::F1_CUTOFF, a, "wavetable-filter-1", accent),
            plot(cutoff_b, b, "wavetable-filter-2", secondary),
        )
    } else {
        let graph_a = make_graph(
            wt::TABLE_POSITION,
            position,
            "wavetable-scan",
            "wavetable-scan-marker",
            accent,
            shape_a,
        );
        let graph_b = make_graph(
            wt::B_POSITION,
            position_b,
            "wavetable-scan-b",
            "wavetable-scan-marker-b",
            secondary,
            shape_b,
        );
        (graph_a, graph_b)
    };
    let section = |header: Div, graph: Div, controls: Vec<Div>| {
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .gap(px(3.))
            .child(header)
            .child(device_composition::plot(theme, graph))
            .child(row().children(controls))
    };
    let amp = div()
        .flex()
        .flex_col()
        .h_full()
        .justify_between()
        .gap(px(4.))
        .child(row().child(heading("amplitude")).child(heading("adsr")))
        .child(device_composition::plot(
            theme,
            contour(envelopes[0], accent, "wavetable-mini-amp"),
        ))
        .child(row().child(attack_dial).child(release_dial))
        .child(interpolation);
    body.child(section(header_a, graph_a, controls_a))
        .children(inline)
        .child(section(header_b, graph_b, controls_b))
        .child(
            device_composition::dense_rail(theme, amp)
                .w(px(150.))
                .flex_shrink_0(),
        )
        .child(output)
}

#[derive(Clone, Copy)]
struct Scope {
    bank: usize,
    warp: wt::Warp,
    expanded: bool,
}

/// One full-band cycle per layer, using the same four phase-aligned frames
/// as the oscillator. The display is independent of the last played note.
fn paint_stack(
    bounds: Bounds<Pixels>,
    window: &mut Window,
    position: f32,
    scope: Scope,
    wave: u32,
    accent: u32,
) {
    static BANKS: [OnceLock<Option<Vec<f32>>>; wt::BANK_NAMES.len()] =
        [const { OnceLock::new() }; wt::BANK_NAMES.len()];
    let Some(bank) = BANKS.get(scope.bank).and_then(|b| {
        b.get_or_init(|| wt::factory_cycles(scope.bank, 48000, 180.).ok())
            .as_ref()
    }) else {
        return;
    };
    let n = usize::from(wt::DEFAULT_WAVETABLE_FRAME_SIZE);
    if bank.len() != 4 * n {
        return;
    }
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    let layers = if scope.expanded { 24 } else { 12 };
    for layer in (0..=layers + 1).rev() {
        let selected = layer == 0;
        let t = if selected {
            position
        } else {
            (layer - 1) as f32 / layers as f32
        };
        let index = (3. * t).floor().min(2.) as usize;
        let mix = 3. * t - index as f32;
        let mut path = PathBuilder::stroke(px(if selected { 1.9 } else { 0.8 }));
        for i in 0..=n {
            let phase = scope.warp.phase((i % n) as f64 / n as f64) * n as f64;
            let at = phase as usize;
            let morph = |sample: usize| {
                let a = index * n + sample % n;
                bank[a] + mix * (bank[a + n] - bank[a])
            };
            let x = morph(at);
            let sample = scope
                .warp
                .shape(f64::from(x + (morph(at + 1) - x) * phase.fract() as f32))
                as f32;
            let p = point(
                bounds.origin.x + px(w * (0.035 + 0.15 * t + 0.78 * i as f32 / n as f32)),
                bounds.origin.y + px(h * (0.76 - 0.52 * t - 0.20 * sample)),
            );
            if i == 0 {
                path.move_to(p);
            } else {
                path.line_to(p);
            }
        }
        if let Ok(path) = path.build() {
            let color = if selected {
                gpui::Hsla::from(rgb(accent))
            } else {
                gpui::Hsla::from(rgb(wave)).opacity(0.24 + 0.33 * (1. - t))
            };
            window.paint_path(path, color);
        }
    }
}

/// Show the linear response at the project's rate. The drive saturator
/// is level-dependent and is intentionally excluded.
fn paint_response(
    bounds: Bounds<Pixels>,
    window: &mut Window,
    filter: wt::Filter,
    hz: f32,
    color: u32,
    grid: u32,
) {
    let w = f32::from(bounds.size.width);
    let h = f32::from(bounds.size.height);
    let xy = |x: f32, y: f32| point(bounds.origin.x + px(x * w), bounds.origin.y + px(y * h));
    let mut lines = PathBuilder::stroke(px(1.));
    for f in [100_f32, 1000., 10000.] {
        let t = (f / 20.).log10() / 3.;
        lines.move_to(xy(t, 0.));
        lines.line_to(xy(t, 1.));
    }
    lines.move_to(xy(0., 0.25));
    lines.line_to(xy(1., 0.25));
    if let Ok(path) = lines.build() {
        window.paint_path(path, gpui::Hsla::from(rgb(grid)).opacity(0.28));
    }
    let mut path = PathBuilder::stroke(px(1.7));
    let y =
        |f| (0.25 - 20. * filter.magnitude(f).max(0.0001).log10() as f32 / 64.).clamp(0.02, 0.98);
    path.move_to(xy(0., y(20.)));
    for i in 1..=192 {
        let t = i as f32 / 192.;
        path.line_to(xy(t, y(20. * 1000f64.powf(f64::from(t)))));
    }
    if let Ok(path) = path.build() {
        window.paint_path(path, rgb(color));
    }
    let at = xy((hz / 20.).log10() / 3., y(f64::from(hz)));
    window.paint_quad(
        gpui::fill(
            Bounds::new(
                point(at.x - px(3.), at.y - px(3.)),
                gpui::size(px(6.), px(6.)),
            ),
            rgb(color),
        )
        .corner_radii(px(3.)),
    );
}

fn contour(env: wt::Envelope, color: u32, tag: &'static str) -> Div {
    div().size_full().debug_selector(move || tag.into()).child(
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let cycle = env.attack + env.decay;
                let gate = if env.looping && cycle > 0 {
                    cycle * 2
                } else {
                    cycle + (cycle + env.release).max(4) / 4
                };
                let total = gate + env.release;
                let mut path = PathBuilder::stroke(px(1.7));
                let level = env.held(gate);
                for i in 0..=256 {
                    let frame = total * i / 256;
                    let value = if frame < gate {
                        env.held(frame)
                    } else {
                        env.released(level, frame - gate)
                    };
                    let at = point(
                        bounds.origin.x + px(3.) + (bounds.size.width - px(6.)) * (i as f32 / 256.),
                        bounds.origin.y
                            + px(4.)
                            + (bounds.size.height - px(8.)) * (1. - value as f32),
                    );
                    if i == 0 {
                        path.move_to(at)
                    } else {
                        path.line_to(at)
                    }
                }
                if let Ok(path) = path.build() {
                    window.paint_path(path, rgb(color));
                }
            },
        )
        .size_full(),
    )
}

/// Show the cached original, highlighting the span covered by the scan window.
fn sample_graph(
    view: &EditorView,
    device: &hex_project::Device,
    size: u16,
    position: f32,
    tag: &'static str,
) -> Div {
    use crate::editor::overview_waveform;
    let Some((state, asset)) = view.state.as_ref().and_then(|state| {
        let reference = device.state().asset_references().first()?;
        Some((state, state.project.device_asset(reference.asset)?))
    }) else {
        return div().child(theme::text("sample unavailable"));
    };
    if state.project.asset_offline(asset.id()) {
        return div().child(theme::text("sample offline"));
    }
    if view.sampler_source_overview(asset).is_none() {
        return div().child(theme::text("waveform unavailable"));
    }
    let width = f64::from(size) / asset.source_frames().max(1) as f64;
    let start = f64::from(position) * (1. - width);
    let name = asset
        .path()
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    div()
        .size_full()
        .flex()
        .flex_col()
        .child(
            div()
                .text_size(px(10.))
                .w_full()
                .truncate()
                .child(theme::text(name.as_ref())),
        )
        .child(
            overview_waveform::render(
                overview_waveform::Source::Sampler {
                    table: state.source_overviews.clone(),
                    asset: asset.id(),
                },
                view.timeline_caches.overview_waveform_cache.clone(),
                Some((start, start + width)),
            )
            .w_full()
            .flex_1()
            .min_h_0()
            .debug_selector(move || tag.into()),
        )
}
