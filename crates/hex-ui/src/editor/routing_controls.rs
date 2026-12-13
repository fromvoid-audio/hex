//! Canonical routing controls shared by Arrangement and Session.
use super::{EditorView, device_panel};
use crate::theme;
use gpui::{Context, Div, div, prelude::*, px, rgb};
use hex_project::{Command, RoutingOwner};

impl EditorView {
    pub(super) fn routing_toggle_button(
        &self,
        open: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        let (background, text) = if open {
            (
                active_theme.color(theme::PaletteRole::Secondary),
                active_theme.color(theme::PaletteRole::Background),
            )
        } else {
            super::track_gain::activator_colors(active_theme, false)
        };
        let tooltip = if open {
            "hide track audio and midi routing"
        } else {
            "show track audio and midi routing"
        };
        hex_widgets::action(
            theme::text("routing"),
            theme::action_style(active_theme).with_state_colors(background, text),
        )
        .id("routing-toggle")
        .debug_selector(|| "routing-toggle".into())
        .h(px(14.0))
        .px(px(4.0))
        .text_size(px(9.0))
        .border_1()
        .border_color(rgb(theme::control_style(active_theme).border))
        .flex_shrink_0()
        .tooltip(move |_, cx| {
            cx.new(|_| super::transport::MiniTooltip {
                kind: crate::tooltips::Kind::Identification,
                description: theme::text(tooltip),
            })
            .into()
        })
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(|view, _, _, cx| {
            cx.stop_propagation();
            view.surfaces.timeline.update(cx, |surface, cx| {
                surface.state.routing_open = !surface.state.routing_open;
                surface.state.routing_page = 0;
                cx.notify();
            });
            cx.notify();
        }))
    }

    pub(super) fn routing_controls(&self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let mut panel = div().id("routing-controls").flex_shrink_0();
        if !self.surfaces.timeline.read(cx).state.routing_open {
            return panel;
        }
        let Some(state) = self.state.as_ref() else {
            return panel;
        };
        let active_theme = theme::ActiveTheme::get(cx);
        panel = panel
            .max_h(px(130.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .px_2()
            .py_1()
            .gap_1()
            .text_xs()
            .bg(rgb(theme::color_in(
                active_theme,
                theme::PaletteRole::Surface,
            )))
            .border_t_1()
            .border_color(rgb(theme::color_in(
                active_theme,
                theme::PaletteRole::Border,
            )));
        if let Some(destination) = self.session_grid.focused_return {
            if let Some(bus) = state
                .project
                .return_tracks()
                .iter()
                .find(|bus| bus.id() == destination)
            {
                panel = panel.child(theme::text(format!(
                    "{} · return inputs",
                    hex_session::service::text::verbatim(bus.name())
                )));
                for source in state
                    .project
                    .return_tracks()
                    .iter()
                    .filter(|bus| bus.id() != destination)
                {
                    let id = source.id();
                    let gain = state
                        .project
                        .authored_routing()
                        .iter()
                        .find(|feed| feed.source() == id && feed.destination() == destination)
                        .map_or(0.0, |feed| feed.gain());
                    panel = panel.child(gain_row(
                        (RoutingOwner::Return(id), RoutingOwner::Return(destination)),
                        source.name(),
                        gain,
                        format!("return-feed-{}-{}", id.value(), destination.value()),
                        move |gain| {
                            Command::from(hex_project::RoutingCommand::SetReturnFeed {
                                source: id,
                                destination,
                                gain,
                            })
                        },
                        cx,
                    ));
                }
            }
            return panel;
        }
        let Some(destination) = self.selected_track.and_then(|id| state.project.track(id)) else {
            return panel.child(theme::text("select a track to edit routing"));
        };
        let destination_id = destination.id();
        let count =
            state.project.tracks().len().saturating_sub(1) + state.project.return_tracks().len();
        let last_page = count.saturating_sub(1) / 16;
        let page = self
            .surfaces
            .timeline
            .read(cx)
            .state
            .routing_page
            .min(last_page);
        if last_page != 0 {
            panel = panel.child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        button(
                            active_theme,
                            "◀",
                            "previous routing sources",
                            "routing-previous".into(),
                        )
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.surfaces.timeline.update(cx, |surface, cx| {
                                surface.state.routing_page = page.saturating_sub(1);
                                cx.notify();
                            });
                            cx.notify();
                        })),
                    )
                    .child(theme::text(format!(
                        "sources · page {} of {}",
                        page + 1,
                        last_page + 1
                    )))
                    .child(
                        button(
                            active_theme,
                            "▶",
                            "next routing sources",
                            "routing-next".into(),
                        )
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.surfaces.timeline.update(cx, |surface, cx| {
                                surface.state.routing_page = (page + 1).min(last_page);
                                cx.notify();
                            });
                            cx.notify();
                        })),
                    ),
            );
        }

        panel = panel.child(theme::text(format!(
            "{} · additive stereo inputs before effects",
            hex_session::service::text::verbatim(destination.name())
        )));
        for source in state
            .project
            .tracks()
            .iter()
            .filter(|track| track.id() != destination_id)
            .map(|track| (RoutingOwner::Track(track.id()), track.name()))
            .chain(
                state
                    .project
                    .return_tracks()
                    .iter()
                    .map(|bus| (RoutingOwner::Return(bus.id()), bus.name())),
            )
            .skip(page * 16)
            .take(16)
        {
            let (owner, name) = source;
            let gain = state
                .project
                .audio_feeds()
                .iter()
                .find(|feed| feed.source() == owner && feed.destination() == destination_id)
                .map_or(0.0, |feed| feed.gain());
            let key = match owner {
                RoutingOwner::Track(id) => format!("track-{}", id.value()),
                RoutingOwner::Return(id) => format!("return-{}", id.value()),
                RoutingOwner::Main => continue,
            };
            panel = panel.child(gain_row(
                (owner, RoutingOwner::Track(destination_id)),
                name,
                gain,
                format!("audio-feed-{key}-{}", destination_id.value()),
                move |gain| {
                    Command::from(hex_project::RoutingCommand::SetAudioFeed {
                        source: owner,
                        destination: destination_id,
                        gain,
                    })
                },
                cx,
            ));
        }
        if destination.instrument().is_some() {
            panel = panel.child(theme::text(
                "midi source · replaces local notes; upstream routes follow their source",
            ));
            let selected = state
                .project
                .midi_routes()
                .iter()
                .find(|route| route.destination() == destination_id)
                .map(|route| route.source());
            let source_name = selected
                .and_then(|id| state.project.track(id))
                .map_or("local", |track| track.name());
            panel = panel.child(theme::text(format!("selected midi source · {source_name}")));
            let mut sources = div().flex().flex_wrap().gap_1();
            for (source, name) in std::iter::once((None, "local")).chain(
                state
                    .project
                    .tracks()
                    .iter()
                    .filter(|track| track.id() != destination_id)
                    .map(|track| (Some(track.id()), track.name()))
                    .skip(page * 16)
                    .take(16),
            ) {
                let key = source.map_or(0, |id| id.value());
                let label = format!("{} {}", if selected == source { "●" } else { "○" }, name);
                sources = sources.child(
                    button(
                        active_theme,
                        label,
                        "select midi event source",
                        format!("midi-route-{key}"),
                    )
                    .on_hover(cx.listener(move |v, h: &bool, _, cx| {
                        if let Some(id) = source {
                            v.hover_route(
                                RoutingOwner::Track(id),
                                RoutingOwner::Track(destination_id),
                                *h,
                                cx,
                            )
                        }
                    }))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        device_panel::enqueue_return_edit(
                            view,
                            Command::from(hex_project::RoutingCommand::SetMidiSource {
                                destination: destination_id,
                                source,
                            }),
                            cx,
                        );
                        cx.notify();
                    })),
                );
            }
            panel = panel.child(sources);
        }
        panel
    }
}
fn gain_row(
    path: (RoutingOwner, RoutingOwner),
    name: &str,
    gain: f32,
    key: String,
    command: impl Fn(f32) -> Command + Copy + 'static,
    cx: &mut Context<EditorView>,
) -> gpui::Stateful<Div> {
    let active_theme = theme::ActiveTheme::get(cx);
    div()
        .id(gpui::ElementId::Name(format!("{key}-path").into()))
        .on_hover(cx.listener(move |v, h: &bool, _, cx| v.hover_route(path.0, path.1, *h, cx)))
        .flex()
        .items_center()
        .gap_1()
        .child(
            div()
                .w(px(160.0))
                .truncate()
                .child(theme::text(hex_session::service::text::verbatim(name))),
        )
        .child(
            button(
                active_theme,
                "−",
                "decrease feed gain",
                format!("{key}-down"),
            )
            .on_click(cx.listener(move |view, _, _, cx| {
                device_panel::enqueue_return_edit(view, command((gain - 0.1).clamp(0.0, 2.0)), cx);
                cx.notify();
            })),
        )
        .child(
            div()
                .w(px(40.0))
                .child(theme::text(format!("{:.0}%", gain * 100.0))),
        )
        .child(
            button(active_theme, "+", "increase feed gain", format!("{key}-up")).on_click(
                cx.listener(move |view, _, _, cx| {
                    device_panel::enqueue_return_edit(
                        view,
                        command((gain + 0.1).clamp(0.0, 2.0)),
                        cx,
                    );
                    cx.notify();
                }),
            ),
        )
        .child(
            button(active_theme, "×", "remove feed", format!("{key}-remove")).on_click(
                cx.listener(move |view, _, _, cx| {
                    device_panel::enqueue_return_edit(view, command(0.0), cx);
                    cx.notify();
                }),
            ),
        )
}

fn button(
    active_theme: theme::ActiveTheme,
    label: impl Into<String>,
    tooltip: &'static str,
    key: String,
) -> gpui::Stateful<Div> {
    hex_widgets::action(theme::text(label.into()), theme::action_style(active_theme))
        .id(gpui::ElementId::Name(key.clone().into()))
        .debug_selector(move || key.clone())
        .px_1()
        .h(px(21.0))
        .tooltip(move |_, cx| {
            cx.new(|_| super::transport::MiniTooltip {
                kind: crate::tooltips::Kind::Identification,
                description: tooltip.into(),
            })
            .into()
        })
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::*;
    use gpui::{Entity, Modifiers, MouseButton, TestAppContext, VisualTestContext, size};
    use hex_project::{Created, Editor, Project, TrackId};
    use std::sync::Arc;
    fn fixture(
        cx: &mut TestAppContext,
    ) -> (gpui::AnyWindowHandle, Entity<EditorView>, TrackId, TrackId) {
        let mut editor = Editor::new(Project::new(48000).unwrap(), 8).unwrap();
        let mut tracks = Vec::new();
        for name in ["source", "destination"] {
            let Created::Track(track) = editor
                .execute(Command::from(
                    hex_project::TrackCommand::InsertTrackWithDevice {
                        name: name.into(),
                        before_track: None,
                        slot: hex_project::TrackDeviceSlot::Instrument,
                        state: hex_project::default_instrument_state()
                            .expect("fixture instrument state"),
                    },
                ))
                .unwrap()
            else {
                panic!("track")
            };
            tracks.push(track);
        }
        let (source, destination) = (tracks[0], tracks[1]);
        editor
            .execute(Command::from(hex_project::RoutingCommand::SetAudioFeed {
                source: RoutingOwner::Track(source),
                destination,
                gain: 0.5,
            }))
            .unwrap();
        editor
            .execute(Command::from(hex_project::RoutingCommand::SetMidiSource {
                destination,
                source: Some(source),
            }))
            .unwrap();
        let (handle, entity) = super::super::clip_drag_ui_test::editor_window(
            cx,
            editor.project().clone(),
            Arc::default(),
        );
        entity.update(cx, |view, cx| {
            view.surfaces.timeline.update(cx, |surface, cx| {
                surface.state.routing_open = true;
                cx.notify();
            });
            view.selected_track = Some(destination);
            view.audio_detail.clip_view_open = false;
            cx.notify();
        });
        (handle, entity, source, destination)
    }
    #[gpui::test]
    fn routing_panel_edits_a_feed_through_the_canonical_command_at_minimum_size(
        cx: &mut TestAppContext,
    ) {
        let (handle, entity, source, destination) = fixture(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(880.0), px(540.0)));
        visual.run_until_parked();
        let bounds = visual
            .debug_bounds(Box::leak(
                format!(
                    "audio-feed-track-{}-{}-up",
                    source.value(),
                    destination.value()
                )
                .into_boxed_str(),
            ))
            .unwrap();
        visual.simulate_mouse_down(bounds.center(), MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(bounds.center(), MouseButton::Left, Modifiers::default());
        entity.update(&mut visual, |view, _| { assert!(matches!((view.test_probes.last_enqueued_edit).as_ref().and_then(|c| c.as_routing()).cloned(), Some(hex_project::RoutingCommand::SetAudioFeed { source: RoutingOwner::Track(actual), destination: target, gain }) if actual == source && target == destination && (gain - 0.6).abs() < 0.00001)); });
    }
    #[gpui::test]
    fn selecting_local_midi_restores_the_destination_authored_source(cx: &mut TestAppContext) {
        let (handle, entity, _, destination) = fixture(cx);
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let bounds = visual.debug_bounds("midi-route-0").unwrap();
        visual.simulate_mouse_down(bounds.center(), MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(bounds.center(), MouseButton::Left, Modifiers::default());
        entity.update(&mut visual, |view, _| { assert!(matches!((view.test_probes.last_enqueued_edit).as_ref().and_then(|c| c.as_routing()).cloned(), Some(hex_project::RoutingCommand::SetMidiSource { destination: target, source: None }) if target == destination)); });
    }

    #[gpui::test]
    fn routing_toggle_lives_in_main_header_and_preserves_track_selection(cx: &mut TestAppContext) {
        let (handle, entity, source, destination) = fixture(cx);
        entity.update(cx, |view, cx| {
            view.surfaces.timeline.update(cx, |surface, cx| {
                surface.state.routing_open = false;
                cx.notify();
            });
            view.selected_track = Some(destination);
            cx.notify();
        });
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.0), px(720.0)));
        visual.run_until_parked();

        // Arrangement main track header hosts the routing toggle.
        let main_header = visual
            .debug_bounds("main-track-header")
            .expect("arrangement main track header");
        let toggle = visual
            .debug_bounds("routing-toggle")
            .expect("routing toggle in main track header");
        assert!(toggle.left() >= main_header.left() && toggle.right() <= main_header.right());
        assert!(toggle.top() >= main_header.top() && toggle.bottom() <= main_header.bottom());

        // Clicking routing opens the panel without selecting Main (preserving selected track).
        visual.simulate_click(toggle.center(), Modifiers::default());
        visual.run_until_parked();
        entity.read_with(&visual, |view, cx| {
            assert!(view.surfaces.timeline.read(cx).state.routing_open);
            assert_eq!(view.selected_track, Some(destination));
        });
        let feed_up = Box::leak(
            format!(
                "audio-feed-track-{}-{}-up",
                source.value(),
                destination.value()
            )
            .into_boxed_str(),
        );
        assert!(visual.debug_bounds(feed_up).is_some());

        // Session/Console main header also hosts the routing toggle and preserves selection.
        entity.update(&mut visual, |view, cx| {
            view.mode = crate::editor::EditorMode::Session;
            cx.notify();
        });
        visual.run_until_parked();
        let console_main = visual
            .debug_bounds("console-main-header")
            .expect("console main header");
        let console_toggle = visual
            .debug_bounds("routing-toggle")
            .expect("routing toggle in console main header");
        assert!(
            console_toggle.left() >= console_main.left()
                && console_toggle.right() <= console_main.right()
        );
        visual.simulate_click(console_toggle.center(), Modifiers::default());
        visual.run_until_parked();
        entity.read_with(&visual, |view, cx| {
            assert!(!view.surfaces.timeline.read(cx).state.routing_open);
            assert_eq!(view.selected_track, Some(destination));
        });
    }
}
