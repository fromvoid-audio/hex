//! Square display and disclosure controls share one footer baseline.
use super::*;
use display::Mode;

#[derive(Clone, Copy)]
pub(super) enum Icon {
    Sidechain,
    Advanced,
    View(Mode),
}

impl Icon {
    fn label(self) -> &'static str {
        match self {
            Self::Sidechain => "sidechain",
            Self::Advanced => "advanced",
            Self::View(mode) => mode.label(),
        }
    }

    fn strokes(self) -> &'static [&'static [(u8, u8)]] {
        match self {
            Self::Sidechain => &[
                &[(1, 2), (13, 2)],
                &[(1, 12), (4, 12), (6, 6), (8, 12), (13, 12)],
            ],
            Self::Advanced => &[
                &[(1, 3), (13, 3)],
                &[(1, 7), (13, 7)],
                &[(1, 11), (13, 11)],
                &[(4, 1), (4, 5)],
                &[(10, 5), (10, 9)],
                &[(6, 9), (6, 13)],
            ],
            Self::View(Mode::Meters) => {
                &[&[(2, 12), (2, 8)], &[(7, 12), (7, 5)], &[(12, 12), (12, 1)]]
            }
            Self::View(Mode::Curve) => &[&[(1, 13), (8, 5), (13, 3)]],
            Self::View(Mode::Activity) => &[&[
                (1, 7),
                (2, 4),
                (3, 2),
                (5, 2),
                (6, 4),
                (8, 10),
                (9, 12),
                (11, 12),
                (12, 10),
                (13, 7),
            ]],
        }
    }
}

pub(super) fn button(
    theme: theme::ActiveTheme,
    device: DeviceId,
    icon: Icon,
    active: bool,
) -> Stateful<Div> {
    let label = icon.label();
    let role = if active {
        theme::PaletteRole::Secondary
    } else {
        theme::PaletteRole::Muted
    };
    let color = theme::color_in(theme, role);
    let focus = theme::color_in(theme, theme::PaletteRole::Primary);
    let hover = theme::color_in(theme, theme::PaletteRole::Hover);
    div()
        .id((label, device.value()))
        .size(px(20.0))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .border_1()
        .border_color(gpui::transparent_black())
        .hover(move |el| el.bg(rgb(hover)))
        .focus(move |el| el.border_color(rgb(focus)))
        .tooltip(move |_, cx| {
            cx.new(|_| super::super::super::transport::MiniTooltip {
                kind: crate::tooltips::Kind::control(label),
                description: match icon {
                    Icon::Sidechain => "show or hide key routing and eq",
                    Icon::Advanced => "show or hide envelope and output settings",
                    Icon::View(Mode::Curve) => "input −60…0 db · output −66…24 db",
                    Icon::View(Mode::Meters) => "input, gain reduction and output",
                    Icon::View(Mode::Activity) => "recent levels and gain reduction",
                }
                .into(),
            })
            .into()
        })
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    let mut path =
                        PathBuilder::stroke(px(if matches!(icon, Icon::View(Mode::Meters)) {
                            2.5
                        } else {
                            1.4
                        }));
                    for stroke in icon.strokes() {
                        for (i, &(x, y)) in stroke.iter().enumerate() {
                            let p = bounds.origin + point(px(f32::from(x)), px(f32::from(y)));
                            if i == 0 {
                                path.move_to(p);
                            } else {
                                path.line_to(p);
                            }
                        }
                    }
                    if let Ok(path) = path.build() {
                        window.paint_path(path, rgb(color));
                    }
                },
            )
            .size(px(14.0)),
        )
}

pub(super) fn toggles(
    cx: &mut Context<EditorView>,
    device: DeviceId,
    open: Panels,
) -> (Stateful<Div>, Stateful<Div>) {
    let theme = theme::ActiveTheme::get(cx);
    let toggle = |icon: Icon, active, field: fn(&mut Panels) -> &mut bool| {
        button(theme, device, icon, active)
            .debug_selector(move || {
                format!("compressor-toggle-{}-{}", icon.label(), device.value())
            })
            .tab_index(0)
            .on_click(cx.listener(move |view, _, _, cx| {
                if super::super::finalize_controls(view, cx) {
                    let value = field(
                        view.device_panel
                            .compressor_panels
                            .entry(device)
                            .or_default(),
                    );
                    *value = !*value;
                    cx.notify();
                }
            }))
    };
    (
        toggle(Icon::Sidechain, open.sidechain, |p| &mut p.sidechain),
        toggle(Icon::Advanced, open.advanced, |p| &mut p.advanced),
    )
}
