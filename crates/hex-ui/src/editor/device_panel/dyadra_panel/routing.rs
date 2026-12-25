//! Internal modulation uses each note's own oscillator, envelope and expression
//! history. Shared modulation stays in the device housing, with its normal
//! mapping drag and target feedback on every eligible parameter.
use super::*;
use gpui::{IntoElement, RenderOnce};

#[derive(Clone, Copy)]
enum Edit {
    Depth(usize, usize, f64),
    Copy,
    Clear,
}

fn submit(view: &mut EditorView, id: DeviceId, side: usize, edit: Edit) {
    if view.device_control_pending() || view.device_panel.gesture.snapshot().is_some() {
        view.error = Some("finish the current edit before changing voice routing".into());
        return;
    }
    let Some(original) = view
        .state
        .as_ref()
        .and_then(|s| s.project.device(id))
        .map(|d| d.state())
    else {
        return;
    };
    let Ok(mut matrix) = Matrix::read(original) else {
        view.error = Some("voice routing unavailable".into());
        return;
    };
    match edit {
        Edit::Depth(row, col, value) => {
            if !matrix.set(side, row, col, value) {
                view.error = Some("invalid voice depth".into());
                return;
            }
        }
        Edit::Copy => matrix.copy_to_other(side),
        Edit::Clear => matrix.clear(side),
    }
    match matrix.write(original) {
        Ok(state) if &state != original => {
            let _ = view.enqueue_device_barrier(Request::Edit(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceState { device: id, state },
            )));
        }
        Ok(_) => {}
        Err(_) => view.error = Some("voice routing edit was refused".into()),
    }
}

#[derive(IntoElement)]
struct Depth {
    editor: gpui::WeakEntity<EditorView>,
    id: DeviceId,
    side: usize,
    target: usize,
    source: usize,
    value: f64,
}
impl RenderOnce for Depth {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            editor,
            id,
            side,
            target,
            source,
            value,
        } = self;
        let Some(owner) = editor.upgrade() else {
            return div();
        };
        let view = owner.read(cx);
        let generation = view.project_generation;
        let Some(revision) = view.state.as_ref().map(|s| s.revision) else {
            return div();
        };
        let pending = view.device_control_pending();
        let name = format!("dyadra-depth-{}-{side}-{target}-{source}", id.value());
        let style = theme::control_style(&*cx);
        let config = NumericSpec::new(-100., 100., 0., NumericScale::Bipolar, 2, None::<&str>)
            .and_then(|spec| {
                NumericControlConfig::new(
                    name.clone(),
                    theme::text(format!("{} to {}", SOURCES[source], TARGETS[target])),
                    NumericControlPresentation::FilledSlider,
                    spec,
                    value * 100.,
                    style,
                )
            })
            .and_then(|config| config.with_value_drag_steps(1., 0.1));
        let Ok(config) = config else {
            return div().child(theme::text("unavailable"));
        };
        let key = ElementId::Name(format!("{name}-{generation}-{revision}").into());
        let control = window.use_keyed_state(key, cx, |_, cx: &mut Context<NumericControl>| {
            cx.subscribe_self(move |_, event: &NumericControlEvent, cx| {
                if event.phase != NumericEventPhase::Commit {
                    return;
                }
                let amount = event.value / 100.;
                let _ = editor.update(cx, |v, cx| {
                    if v.project_generation == generation
                        && v.state.as_ref().is_some_and(|s| s.revision == revision)
                    {
                        submit(v, id, side, Edit::Depth(target, source, amount));
                    }
                    cx.notify();
                });
            })
            .detach();
            NumericControl::from_config(cx, config)
        });
        control.update(cx, |c, cx| {
            let _ = c.set_external_style(style, cx);
            if !pending {
                let _ = c.set_external_value(value * 100., cx);
            }
        });
        div()
            .debug_selector(move || name.clone())
            .w(px(52.))
            .h(px(15.))
            .flex_shrink_0()
            .child(control)
    }
}
fn field(cx: &Context<EditorView>, id: DeviceId, s: Selection, m: &Matrix, source: usize) -> Depth {
    let side = usize::from(s.b);
    Depth {
        editor: cx.weak_entity(),
        id,
        side,
        target: s.target,
        source,
        value: m.depth(side, s.target, source).unwrap_or_default(),
    }
}
pub(super) fn compact(
    cx: &mut Context<EditorView>,
    device: &hex_project::Device,
    s: Selection,
    chooser: Div,
) -> Div {
    let id = device.id();
    let Ok(m) = Matrix::read(device.state()) else {
        return div().child(theme::text("voice routing unavailable"));
    };
    let chooser = chooser.child(tab(
        cx,
        id,
        "expand matrix",
        false,
        Selection {
            page: Page::Matrix,
            ..s
        },
    ));
    let mut destinations = column()
        .id(("dyadra-targets", id.value()))
        .overflow_y_scroll()
        .h(px(147.))
        .w(px(102.));
    for (target, name) in TARGETS.iter().enumerate() {
        destinations = destinations.child(
            tab(cx, id, name, s.target == target, Selection { target, ..s }).flex_shrink_0(),
        );
    }
    let mut inputs = div()
        .flex()
        .flex_wrap()
        .content_start()
        .gap(px(4.))
        .w(px(310.))
        .h(px(147.))
        .id(("dyadra-sources", id.value()))
        .overflow_y_scroll();
    for (source, name) in SOURCES.iter().enumerate() {
        inputs = inputs.child(
            row()
                .w(px(148.))
                .justify_between()
                .child(theme::text(*name))
                .child(field(cx, id, s, &m, source)),
        );
    }
    column()
        .child(chooser)
        .child(row().child(destinations).child(inputs))
}
pub(super) fn expanded(
    cx: &mut Context<EditorView>,
    device: &hex_project::Device,
    s: Selection,
    nav: Div,
) -> Div {
    let id = device.id();
    let Ok(m) = Matrix::read(device.state()) else {
        return div().child(theme::text("voice routing unavailable"));
    };
    let mut nav = nav
        .child(tab(cx, id, "layer a", !s.b, Selection { b: false, ..s }))
        .child(tab(cx, id, "layer b", s.b, Selection { b: true, ..s }));
    for (name, edit) in [
        (if s.b { "copy to a" } else { "copy to b" }, Edit::Copy),
        ("clear layer", Edit::Clear),
    ] {
        nav = nav.child(
            div()
                .id((name, id.value()))
                .cursor_pointer()
                .child(theme::text(name))
                .on_click(cx.listener(move |v, _, _, cx| {
                    submit(v, id, usize::from(s.b), edit);
                    cx.notify();
                })),
        );
    }
    let mut header = row().child(div().w(px(98.)).child(theme::text("depth %")));
    for name in [
        "amp", "mod", "lfo 1", "fx", "lfo 2", "spread", "vel", "key", "bend", "press", "wheel",
        "rand", "note ±", "slide", "x amp", "x mod", "x lfo1", "x fx", "x lfo2",
    ] {
        header = header.child(div().w(px(52.)).child(theme::text(name)));
    }
    let editor = cx.weak_entity();
    let side = usize::from(s.b);
    let list = gpui::uniform_list(
        ("dyadra-grid", id.value()),
        TARGETS.len(),
        move |range, _, _| {
            range
                .map(|target| {
                    let mut line = row()
                        .h(px(18.))
                        .child(div().w(px(98.)).child(theme::text(TARGETS[target])));
                    for source in 0..SOURCES.len() {
                        let value = m.depth(side, target, source).unwrap_or_default();
                        line = line.child(Depth {
                            editor: editor.clone(),
                            id,
                            side,
                            target,
                            source,
                            value,
                        });
                    }
                    line
                })
                .collect()
        },
    )
    .size_full();
    let grid = div()
        .debug_selector(|| "dyadra-grid".into())
        .h(px(138.))
        .w(px(1180.))
        .child(list);
    column().child(nav).child(header).child(grid)
}
