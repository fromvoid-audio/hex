use super::*;
use crate::{editor::clip_chrome, theme::PaletteRole::*};
use hex_widgets::{
    NumericControl, NumericControlConfig, NumericControlEvent, NumericControlKind,
    NumericControlPresentation, NumericEventPhase, NumericScale, NumericSpec,
};

pub(super) struct Slider {
    field: Control,
    control: gpui::Entity<NumericControl>,
    _subscription: Subscription,
}

fn row() -> Div {
    div().flex().items_center().gap(px(6.)).w_full()
}

impl Panel {
    fn slider(
        &mut self,
        g: &Generator,
        field: Control,
        label: &'static str,
        value: u8,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = theme::ActiveTheme::get(cx);
        let style = theme::control_style(theme);
        let mut cell = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(3.))
            .child(div().text_color(rgb(style.muted)).child(theme::text(label)));
        if !self.sliders.iter().any(|s| s.field == field) {
            let Some((lo, hi)) = g.bounds(field) else {
                return cell;
            };
            let Ok(spec) = NumericSpec::new(
                lo.into(),
                hi.into(),
                value.into(),
                NumericScale::Linear,
                0,
                None::<&str>,
            )
            .and_then(NumericSpec::with_integer_values) else {
                return cell;
            };
            let Ok(config) = NumericControlConfig::new(
                label,
                theme::text(label),
                NumericControlKind::HorizontalSlider,
                spec,
                value.into(),
                style,
            ) else {
                return cell;
            };
            let control = cx.new(|cx| {
                NumericControl::from_config(
                    cx,
                    config
                        .with_presentation(NumericControlPresentation::FilledSlider)
                        .with_strict_numeric_text()
                        .with_revert_invalid_on_blur(),
                )
            });
            let subscription = cx.subscribe(
                &control,
                move |panel, _, event: &NumericControlEvent, cx| {
                    if matches!(
                        event.phase,
                        NumericEventPhase::Change | NumericEventPhase::Commit
                    ) {
                        panel.adjust(field, event.value.round() as u8, cx);
                    }
                },
            );
            self.sliders.push(Slider {
                field,
                control,
                _subscription: subscription,
            });
        }
        if let Some(binding) = self.sliders.iter().find(|s| s.field == field) {
            binding.control.update(cx, |control, cx| {
                let _ = control.set_external_style(style, cx);
                let _ = control.set_external_value(value.into(), cx);
            });
            cell = cell.child(binding.control.clone());
        }
        cell
    }

    fn button(
        &self,
        id: &'static str,
        label: &'static str,
        active: bool,
        cx: &mut Context<Self>,
        click: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> gpui::Stateful<Div> {
        let theme = theme::ActiveTheme::get(cx);
        hex_widgets::action(theme::text(label), clip_chrome::mode_style(theme, active))
            .id(id)
            .debug_selector(move || id.into())
            .h(px(24.))
            .px(px(8.))
            .text_xs()
            .on_click(cx.listener(move |panel, _, _, cx| click(panel, cx)))
    }

    fn choose(&mut self, kind: Kind, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.upgrade() else {
            return;
        };
        let Some(source) = self.source(editor.read(cx)) else {
            return;
        };
        if self.current(source).is_some_and(|g| g.kind == kind) {
            return;
        }
        let mut g = Generator::new(kind);
        if let Some(old) = self.current(source) {
            g.division = old.division;
            g.root = old.root;
            g.gate = old.gate;
            g.velocity = old.velocity;
        } else {
            // Keep the first pulse in sight on short or vertically scrolled rolls.
            let rows = editor.read(cx).midi_editor.piano_pitch;
            if !rows.contains(g.root)
                && let Some(pitch) = rows.pitch_at(0.75)
            {
                g.root = pitch.min(103);
            }
            while g.division > 4 && g.validate(source.source_length()).is_err() {
                g.division /= 2;
            }
        }
        self.record = false;
        self.change(g, cx);
    }

    fn steps(
        &self,
        g: &Generator,
        beat: Option<BeatTime>,
        gates: &[MidiNoteInsert],
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = theme::ActiveTheme::get(cx);
        let tick = BeatTime::ONE.raw() * 4 / u64::from(g.division);
        let index = beat.map(|b| b.raw() / tick);
        let mut display = div()
            .flex()
            .flex_1()
            .min_h(px(94.))
            .w_full()
            .gap(px(3.))
            .bg(rgb(theme.color(Background)))
            .p(px(7.));
        let rail = g.kind == Kind::Rail;
        let cycle = if g.kind == Kind::Drift { 16 } else { g.length };
        let start = if rail {
            0
        } else {
            index.unwrap_or(0) / u64::from(cycle) * u64::from(cycle)
        };
        if g.kind == Kind::Orbit {
            let hits: Vec<_> = (0..cycle)
                .map(|i| {
                    gates
                        .iter()
                        .any(|n| n.start.raw() / tick == start + u64::from(i))
                })
                .collect();
            // The ring and strip share a clock. Keep twelve o'clock at step one.
            display = display.child(
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, _| {
                        let center = bounds.center();
                        let radius = f32::from(bounds.size.width.min(bounds.size.height)) * 0.40;
                        for (i, &hit) in hits.iter().enumerate() {
                            let phi = std::f32::consts::TAU * i as f32 / f32::from(cycle);
                            let active = index.is_some_and(|n| n % u64::from(cycle) == i as u64);
                            let side = if active {
                                12.
                            } else if hit {
                                9.
                            } else {
                                5.
                            };
                            let origin = point(
                                center.x + px(radius * phi.sin() - side * 0.5),
                                center.y - px(radius * phi.cos() + side * 0.5),
                            );
                            let color = if active {
                                Primary
                            } else if hit {
                                Secondary
                            } else {
                                Muted
                            };
                            window.paint_quad(
                                fill(
                                    Bounds::new(origin, size(px(side), px(side))),
                                    rgb(theme.color(color)),
                                )
                                .corner_radii(px(side * 0.5)),
                            );
                        }
                    },
                )
                .h_full()
                .w(px(132.))
                .flex_shrink_0(),
            );
        }
        for i in 0..if rail { 16 } else { cycle } {
            let step = start + u64::from(i);
            let active = index.is_some_and(|n| n % u64::from(cycle) == u64::from(i));
            let ink = if active {
                Primary
            } else if i % 4 == 0 {
                WarmAccent
            } else {
                Secondary
            };
            let value = if rail {
                g.steps[usize::from(i)]
            } else {
                gates
                    .iter()
                    .find(|n| n.start.raw() / tick == step)
                    .map_or(0, |n| n.pitch.saturating_sub(g.root) + 1)
            };
            let level = if g.kind == Kind::Orbit {
                if value == 0 { 0. } else { 1. }
            } else {
                f32::from(value) / 25.
            };
            let mut column = div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .h_full()
                .items_center()
                .gap(px(3.))
                .opacity(if i < cycle { 1. } else { 0.35 })
                .text_color(rgb(theme.color(if active { Primary } else { Text })))
                .child(theme::text(if value == 0 {
                    "·".to_string()
                } else if g.kind == Kind::Orbit {
                    "●".to_string()
                } else {
                    format!("+{}", value - 1)
                }));
            let mut bar = div()
                .relative()
                .flex_1()
                .w_full()
                .bg(rgb(theme.color(if active { Hover } else { Surface })))
                .child(
                    div()
                        .absolute()
                        .bottom_0()
                        .w_full()
                        .h(relative(level.min(1.)))
                        .bg(rgb(theme.color(ink))),
                );
            if rail {
                let bounds = std::rc::Rc::new(std::cell::Cell::new(None::<Bounds<gpui::Pixels>>));
                let measured = bounds.clone();
                let draw = move |p: gpui::Point<gpui::Pixels>| {
                    let b = bounds.get()?;
                    let ratio = f32::from(b.bottom() - p.y) / f32::from(b.size.height).max(1.);
                    Some((ratio.clamp(0., 1.) * 25.).round() as u8)
                };
                let drag = draw.clone();
                bar = bar
                    .debug_selector(move || format!("generator-step-{i}"))
                    .cursor_pointer()
                    .child(
                        canvas(move |b, _, _| measured.set(Some(b)), |_, _, _, _| {})
                            .absolute()
                            .size_full(),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |panel, event: &MouseDownEvent, _, cx| {
                            if let Some(v) = draw(event.position) {
                                panel.adjust(Control::Step(i), v, cx);
                            }
                        }),
                    )
                    .on_mouse_move(cx.listener(move |panel, event: &MouseMoveEvent, _, cx| {
                        if event.pressed_button == Some(MouseButton::Left)
                            && let Some(v) = drag(event.position)
                        {
                            panel.adjust(Control::Step(i), v, cx);
                        }
                    }));
            }
            column = column
                .child(bar)
                .child(theme::text(format!("{:02}", i + 1)));
            display = display.child(column);
        }
        display
    }
}

impl Render for Panel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::ActiveTheme::get(cx);
        let mut root = div()
            .size_full()
            .track_focus(&self.focus)
            .font_family(theme::FONT_FAMILY)
            .text_xs()
            .bg(rgb(theme.color(Surface)))
            .text_color(rgb(theme.color(Text)))
            .flex()
            .flex_col()
            .p(px(12.))
            .gap(px(9.))
            .on_key_down(
                cx.listener(|panel, event: &gpui::KeyDownEvent, window, cx| {
                    match event.keystroke.key.as_str() {
                        "space" => {
                            let _ = panel.editor.update(cx, |v, cx| {
                                v.toggle_play();
                                cx.notify();
                            });
                        }
                        "escape" => window.remove_window(),
                        _ => {}
                    }
                }),
            );
        let Some(editor) = self.editor.upgrade() else {
            return root;
        };
        let view = editor.read(cx);
        let Some(state) = view.state.clone() else {
            return root;
        };
        let Some(source) = state.project.midi_source(self.clip) else {
            return root;
        };
        let name = state
            .project
            .clip_name(self.clip)
            .filter(|n| !n.is_empty())
            .unwrap_or("midi clip");
        let beat = self.clock(view);
        if view.audio_status().is_some_and(|s| s.playing.load(Acquire)) {
            window.request_animation_frame();
        }
        let gates = view.midi_editor.ghosts.notes.clone();
        let current = self.current(source).cloned();
        let kind = current.as_ref().map(|g| g.kind);
        let mut tabs = row();
        for (k, id, label) in [
            (Kind::Rail, "generator-rail", "rail"),
            (Kind::Orbit, "generator-orbit", "orbit"),
            (Kind::Drift, "generator-drift", "drift"),
        ] {
            tabs = tabs.child(
                self.button(id, label, kind == Some(k), cx, move |panel, cx| {
                    panel.choose(k, cx)
                }),
            );
        }
        root = root.child(
            tabs.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_right()
                    .child(theme::text(hex_session::service::text::verbatim(name))),
            ),
        );
        let Some(base) = current else {
            for (k, id, title, body) in [
                (
                    Kind::Rail,
                    "choose-rail",
                    "rail",
                    "draw pitches and rests across sixteen steps",
                ),
                (
                    Kind::Orbit,
                    "choose-orbit",
                    "orbit",
                    "spread pulses evenly and rotate the rhythm",
                ),
                (
                    Kind::Drift,
                    "choose-drift",
                    "drift",
                    "walk a minor scale with a repeatable seed",
                ),
            ] {
                root = root.child(
                    row()
                        .id(id)
                        .flex_1()
                        .px(px(14.))
                        .gap(px(20.))
                        .bg(rgb(theme.color(Background)))
                        .cursor_pointer()
                        .hover(move |d| d.bg(rgb(theme.color(Hover))))
                        .child(
                            div()
                                .w(px(64.))
                                .text_color(rgb(theme.color(Secondary)))
                                .child(theme::text(title)),
                        )
                        .child(theme::text(body))
                        .on_click(cx.listener(move |p, _, _, cx| p.choose(k, cx))),
                );
            }
            return root.child(theme::text(
                self.message
                    .clone()
                    .unwrap_or_else(|| "choose a generator to add a live layer".into()),
            ));
        };
        let mut g = base.clone();
        if let Some(beat) = beat {
            for &(at, field, value) in &base.moves {
                if at > beat {
                    break;
                }
                let _ = g.set(field, value, None);
            }
        }
        let mut common = row();
        for (field, label, v) in [
            (Control::Root, "root", g.root),
            (Control::Gate, "gate %", g.gate),
            (Control::Velocity, "velocity", g.velocity),
        ] {
            common = common.child(self.slider(&g, field, label, v, cx));
        }
        let mut rates = row().flex_1();
        for (n, id) in [(4, "1/4"), (8, "1/8"), (16, "1/16"), (32, "1/32")] {
            rates = rates.child(self.button(id, id, g.division == n, cx, move |p, cx| {
                if let Some(e) = p.editor.upgrade()
                    && let Some(src) = p.source(e.read(cx))
                    && let Some(mut g) = p.current(src).cloned()
                {
                    g.division = n;
                    p.change(g, cx);
                }
            }));
        }
        root = root
            .child(common.child(rates))
            .child(self.steps(&g, beat, &gates, cx));
        let mut specific = row();
        if g.kind != Kind::Drift {
            specific = specific.child(self.slider(&g, Control::Length, "length", g.length, cx));
        }
        specific = match g.kind {
            Kind::Rail => specific.child(
                div()
                    .flex_1()
                    .child(theme::text("draw semitones · bottom for a rest")),
            ),
            Kind::Orbit => specific
                .child(self.slider(&g, Control::Pulses, "pulses", g.pulses, cx))
                .child(self.slider(&g, Control::Rotate, "rotate", g.rotate, cx)),
            Kind::Drift => specific
                .child(self.slider(&g, Control::Density, "density %", g.density, cx))
                .child(self.slider(&g, Control::Range, "range", g.range, cx))
                .child(self.slider(&g, Control::Seed, "seed", g.seed, cx)),
        };
        let footer = row()
            .child(self.button(
                "generator-record",
                "record moves",
                self.record,
                cx,
                |p, cx| {
                    p.record = !p.record;
                    p.message = None;
                    cx.notify();
                },
            ))
            .child(
                self.button("generator-clear", "clear moves", false, cx, move |p, cx| {
                    let mut next = base.clone();
                    next.moves.clear();
                    p.change(next, cx);
                }),
            )
            .child(div().flex_1())
            .child(
                self.button("generator-remove", "remove", false, cx, |p, cx| {
                    if p.send(
                        MidiCommand::SetMidiGenerator {
                            clip: p.clip,
                            generator: None,
                        },
                        cx,
                    ) {
                        p.record = false;
                    }
                }),
            )
            .child(
                self.button("generator-bake", "bake midi", true, cx, |p, cx| {
                    if p.send(MidiCommand::BakeMidiGenerator { clip: p.clip }, cx) {
                        p.record = false;
                    }
                }),
            );
        let info = self.message.clone().unwrap_or_else(|| {
            format!(
                "{} · {} moves · space to play or pause",
                if self.record {
                    if beat.is_some() {
                        "recording"
                    } else {
                        "waiting for playback"
                    }
                } else {
                    "live"
                },
                g.moves.len()
            )
        });
        root.child(specific).child(footer).child(
            div()
                .text_color(rgb(theme.color(if self.record {
                    Recording
                } else {
                    Muted
                })))
                .child(theme::text(info)),
        )
    }
}
