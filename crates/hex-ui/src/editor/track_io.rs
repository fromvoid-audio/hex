//! Shared Arrangement track header input/output routing pickers, In/Auto/Off
//! monitoring toggle, and track-header drag-to-input assignment.
//!
//! All mutations dispatch canonical `hex_project::Command` edits through the
//! existing Session service boundary (`AssignTrackAudioInput`, `SetMidiSource`,
//! `SetTrackOutput`, `SetTrackInputMonitoring`). This module owns only view
//! popover state and clipped input-picker drop bounds.
use super::{EditorMode, EditorView, device_panel};
use crate::theme;
use gpui::{
    Bounds, Context, Div, ElementId, MouseButton, Pixels, Point, canvas, div, prelude::*, px, rgb,
};
use hex_project::{
    Command, InputMonitoring, Project, ReturnId, RoutingOwner, Track, TrackId,
    TrackOutputDestination,
};
use std::collections::HashMap;

mod menu;
mod trace;
pub(super) use menu::drop_track_header_on_input;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TrackIoMenuKind {
    Input,
    Output,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct TrackIoMenu {
    pub(super) track: TrackId,
    pub(super) kind: TrackIoMenuKind,
    pub(super) generation: u64,
}

#[derive(Default)]
pub(super) struct TrackIoUiState {
    trace: Option<trace::Trace>,
    pub(super) menu: Option<TrackIoMenu>,
    pub(super) focus: Option<gpui::FocusHandle>,
    pub(super) scroll: gpui::ScrollHandle,
    pub(super) search: hex_widgets::TypeAheadSearch,
    pub(super) highlighted: Option<String>,
    pub(super) menu_key: Option<TrackIoMenu>,
    input_bounds_epoch: Option<(u64, u64)>,
    input_bounds: HashMap<TrackId, Bounds<Pixels>>,
}

impl TrackIoUiState {
    pub(in crate::editor) fn leave_surface(&mut self) {
        self.clear_menu();
        self.trace = None;
    }

    pub(in crate::editor) fn clear_menu(&mut self) -> bool {
        let had = self.menu.take().is_some();
        if had {
            self.trace = None;
        }
        self.menu_key = None;
        self.search.clear();
        self.highlighted = None;
        self.scroll = gpui::ScrollHandle::new();
        had
    }

    pub(super) fn sync_menu_state(&mut self) {
        if self.menu_key != self.menu {
            self.menu_key = self.menu;
            self.search.clear();
            self.highlighted = None;
            self.scroll = gpui::ScrollHandle::new();
        }
    }
}

/// Evaluate dropping `source` track's header onto `destination` track's input picker.
/// Returns the exact canonical command that menu selection would run, or an explicit
/// refusal reason when self-routed, stale/deleted, incompatible, or cyclic.
pub(super) fn evaluate_track_header_input_drop(
    project: &Project,
    source: TrackId,
    destination: TrackId,
) -> Result<Command, &'static str> {
    if source == destination {
        return Err("track cannot route into itself");
    }
    let Some(src_track) = project.track(source) else {
        return Err("dragged source track no longer exists");
    };
    let Some(dst_track) = project.track(destination) else {
        return Err("destination track no longer exists");
    };
    // Keep audio vs MIDI signal compatibility explicit:
    // - Group tracks carry audio only.
    // - An instrument destination accepts MIDI from non-group MIDI/instrument tracks,
    //   or audio when the dragged track is audio-only / a group.
    // - An audio destination accepts stereo audio input from any non-cyclic track.
    let source_has_midi_signal = !src_track.is_group()
        && (!src_track.midi_clips().is_empty() || src_track.instrument().is_some());
    let source_audio_only =
        src_track.is_group() || (!source_has_midi_signal && !src_track.clips().is_empty());
    if dst_track.instrument().is_some() && !source_audio_only && !src_track.is_group() {
        let eligible = project
            .eligible_midi_input_sources(destination)
            .map_err(|error| error.0)?;
        if !eligible.contains(&source) {
            return Err("routing cycles are unsupported");
        }
        Ok(Command::from(hex_project::RoutingCommand::SetMidiSource {
            destination,
            source: Some(source),
        }))
    } else {
        let owner = RoutingOwner::Track(source);
        let eligible = project
            .eligible_audio_input_sources(destination)
            .map_err(|error| error.0)?;
        if !eligible.contains(&owner) {
            return Err("routing cycles are unsupported");
        }
        Ok(Command::from(
            hex_project::RoutingCommand::AssignTrackAudioInput {
                destination,
                source: Some(owner),
            },
        ))
    }
}

fn next_monitoring_mode(current: InputMonitoring) -> InputMonitoring {
    match current {
        InputMonitoring::Auto => InputMonitoring::In,
        InputMonitoring::In => InputMonitoring::Off,
        InputMonitoring::Off => InputMonitoring::Auto,
    }
}

fn monitoring_label(mode: InputMonitoring) -> &'static str {
    match mode {
        InputMonitoring::In => "in",
        InputMonitoring::Auto => "auto",
        InputMonitoring::Off => "off",
    }
}

fn track_short_label(project: &Project, id: TrackId) -> String {
    project
        .tracks()
        .iter()
        .enumerate()
        .find(|(_, t)| t.id() == id)
        .map_or_else(
            || "missing".to_owned(),
            |(index, t)| {
                format!(
                    "{} {}",
                    index + 1,
                    hex_session::service::text::verbatim(t.name())
                )
            },
        )
}

fn return_short_label(project: &Project, id: ReturnId) -> String {
    project
        .return_tracks()
        .iter()
        .enumerate()
        .find(|(_, b)| b.id() == id)
        .map_or_else(
            || "missing".to_owned(),
            |(index, b)| {
                let letter = char::from(b'a' + (index.min(25) as u8));
                format!(
                    "{letter} {}",
                    hex_session::service::text::verbatim(b.name())
                )
            },
        )
}

/// The sources shown by the input selector also feed an armed audio take.
pub(super) fn audio_inputs(
    project: &Project,
    id: TrackId,
) -> impl Iterator<Item = (RoutingOwner, f32)> + '_ {
    project
        .audio_feeds()
        .iter()
        .filter(move |feed| feed.destination() == id)
        .map(|feed| (feed.source(), feed.gain()))
        .chain(
            project
                .tracks()
                .iter()
                .filter(move |src| src.output_destination() == TrackOutputDestination::Track(id))
                .map(|src| (RoutingOwner::Track(src.id()), 1.0)),
        )
}

fn input_picker_label(project: &Project, track: &Track) -> String {
    let id = track.id();
    let midi_source = project
        .midi_routes()
        .iter()
        .find(|route| route.destination() == id)
        .map(|route| route.source());
    let audio_sources: Vec<_> = audio_inputs(project, id).map(|(owner, _)| owner).collect();
    if track.instrument().is_some() {
        if let Some(src) = midi_source {
            return format!("m:{}", track_short_label(project, src));
        }
        if audio_sources.is_empty() {
            return "local".to_owned();
        }
    }
    match audio_sources.as_slice() {
        [] => "ext".to_owned(),
        [RoutingOwner::Track(src)] => track_short_label(project, *src),
        [RoutingOwner::Return(bus)] => return_short_label(project, *bus),
        [RoutingOwner::Main] => "main".to_owned(),
        _ => format!("{} in", audio_sources.len()),
    }
}

fn output_picker_label(project: &Project, track: &Track) -> String {
    match track.output_destination() {
        TrackOutputDestination::Default => {
            if let Some(parent) = track.parent_group() {
                project.track(parent).map_or_else(
                    || "missing".to_owned(),
                    |group| hex_session::service::text::verbatim(group.name()),
                )
            } else {
                "main".to_owned()
            }
        }
        TrackOutputDestination::Main => "main".to_owned(),
        TrackOutputDestination::SendsOnly => "sends".to_owned(),
        TrackOutputDestination::Track(target) => track_short_label(project, target),
        TrackOutputDestination::Return(bus) => return_short_label(project, bus),
    }
}

impl EditorView {
    pub(super) fn track_io_drag_hovering_input(&self) -> bool {
        let Some((source, pointer)) = self.sidechain_drag() else {
            return false;
        };
        let Some(epoch) = self
            .state
            .as_ref()
            .map(|state| (self.project_generation, state.revision))
        else {
            return false;
        };
        if self.tracks.io.input_bounds_epoch != Some(epoch) {
            return false;
        }
        self.tracks
            .io
            .input_bounds
            .iter()
            .any(|(&track_id, bounds)| track_id != source && bounds.contains(&pointer))
    }

    /// Compact I/O routing pickers (`in` / `out`) and `in`/`auto`/`off` monitor
    /// toggle placed inside the track header's second line when `header_height >= TRACK_ROW_HEIGHT`.
    pub(super) fn build_track_io_row(
        &mut self,
        project: &Project,
        revision: u64,
        track: &Track,
        cx: &mut Context<Self>,
    ) -> Div {
        let track_id = track.id();
        let generation = self.project_generation;
        let epoch = (generation, revision);
        if self.tracks.io.input_bounds_epoch != Some(epoch) {
            self.tracks.io.input_bounds.clear();
            self.tracks.io.input_bounds_epoch = Some(epoch);
        }
        let drag = self.sidechain_drag();
        let drag_verdict = drag
            .map(|(source, _)| evaluate_track_header_input_drop(project, source, track_id).is_ok());
        let input_open = self.tracks.io.menu
            == Some(TrackIoMenu {
                track: track_id,
                kind: TrackIoMenuKind::Input,
                generation,
            });
        let output_open = self.tracks.io.menu
            == Some(TrackIoMenu {
                track: track_id,
                kind: TrackIoMenuKind::Output,
                generation,
            });
        let input_label = input_picker_label(project, track);
        let output_label = output_picker_label(project, track);
        let entity = cx.entity();
        let active_theme = theme::ActiveTheme::get(cx);
        let valid_outline = rgb(theme::color_in(active_theme, theme::PaletteRole::Primary));
        let invalid_outline = rgb(theme::color_in(active_theme, theme::PaletteRole::Error));
        let border_color = rgb(theme::control_style(active_theme).border);
        let surface = rgb(theme::color_in(active_theme, theme::PaletteRole::Surface));
        let active_bg = rgb(theme::color_in(active_theme, theme::PaletteRole::Raised));
        let text_color = rgb(theme::color_in(active_theme, theme::PaletteRole::Text));

        let input_picker = div()
            .id(("track-input-picker", track_id.value()))
            .debug_selector(move || format!("track-input-picker-{}", track_id.value()))
            .relative()
            .flex_1()
            .min_w_0()
            .h(px(14.0))
            .px(px(2.0))
            .flex()
            .items_center()
            .overflow_hidden()
            .text_size(px(8.5))
            .bg(if input_open { active_bg } else { surface })
            .text_color(text_color)
            .border_1()
            .border_color(border_color)
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |view, _, window, cx| {
                cx.stop_propagation();
                view.toggle_track_io_menu(
                    TrackIoMenu {
                        track: track_id,
                        kind: TrackIoMenuKind::Input,
                        generation,
                    },
                    window,
                    cx,
                );
            }))
            .tooltip(move |_, cx| {
                cx.new(|_| super::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::Identification,
                    description: "input routing · click or drop track header".into(),
                })
                .into()
            })
            .child(div().truncate().child(theme::text(input_label)))
            .child(
                canvas(
                    move |bounds, window, cx| {
                        let mask = window.content_mask().bounds;
                        let clipped = bounds.intersects(&mask).then(|| bounds.intersect(&mask));
                        entity.update(cx, |view, _| {
                            if view.tracks.io.input_bounds_epoch == Some(epoch) {
                                if let Some(rect) = clipped {
                                    view.tracks.io.input_bounds.insert(track_id, rect);
                                } else {
                                    view.tracks.io.input_bounds.remove(&track_id);
                                }
                            }
                        });
                        drag.zip(drag_verdict)
                            .filter(|((_, point), _)| {
                                clipped.is_some_and(|visible| visible.contains(point))
                            })
                            .map(|(_, valid)| valid)
                    },
                    move |bounds, hovered_valid, window, _| {
                        if let Some(valid) = hovered_valid {
                            window.paint_quad(gpui::outline(
                                bounds,
                                if valid {
                                    valid_outline
                                } else {
                                    invalid_outline
                                },
                                gpui::BorderStyle::Solid,
                            ));
                        }
                    },
                )
                .absolute()
                .inset_0(),
            );

        let output_picker = div()
            .id(("track-output-picker", track_id.value()))
            .debug_selector(move || format!("track-output-picker-{}", track_id.value()))
            .flex_1()
            .min_w_0()
            .h(px(14.0))
            .px(px(2.0))
            .flex()
            .items_center()
            .overflow_hidden()
            .text_size(px(8.5))
            .bg(if output_open { active_bg } else { surface })
            .text_color(text_color)
            .border_1()
            .border_color(border_color)
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |view, _, window, cx| {
                cx.stop_propagation();
                view.toggle_track_io_menu(
                    TrackIoMenu {
                        track: track_id,
                        kind: TrackIoMenuKind::Output,
                        generation,
                    },
                    window,
                    cx,
                );
            }))
            .tooltip(move |_, cx| {
                cx.new(|_| super::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::Identification,
                    description: "output routing · click to choose destination".into(),
                })
                .into()
            })
            .child(div().truncate().child(theme::text(output_label)));

        let monitor_button = (!track.is_group()).then(|| {
            let mode = track.input_monitoring();
            let (bg, fg) = match mode {
                InputMonitoring::In => (
                    theme::color_in(active_theme, theme::PaletteRole::Primary),
                    theme::color_in(active_theme, theme::PaletteRole::Background),
                ),
                InputMonitoring::Auto => (
                    theme::color_in(active_theme, theme::PaletteRole::Surface),
                    theme::color_in(active_theme, theme::PaletteRole::Text),
                ),
                InputMonitoring::Off => (
                    theme::color_in(active_theme, theme::PaletteRole::Background),
                    theme::color_in(active_theme, theme::PaletteRole::Muted),
                ),
            };
            let next_mode = next_monitoring_mode(mode);
            div()
                .id(("track-monitor", track_id.value()))
                .debug_selector(move || format!("track-monitor-{}", track_id.value()))
                .w(px(26.0))
                .h(px(14.0))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .text_size(px(8.5))
                .bg(rgb(bg))
                .text_color(rgb(fg))
                .border_1()
                .border_color(border_color)
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |view, _, _, cx| {
                    cx.stop_propagation();
                    if view.project_generation != generation {
                        return;
                    }
                    view.set_track_input_monitoring(track_id, next_mode, cx);
                }))
                .tooltip(move |_, cx| {
                    cx.new(|_| super::transport::MiniTooltip {
                        kind: crate::tooltips::Kind::Identification,
                        description: match mode {
                            InputMonitoring::In => {
                                "input monitor: in · passes input, suppresses clips · click for off"
                            }
                            InputMonitoring::Auto => {
                                "input monitor: auto · passes when armed, inhibits on clips · click for in"
                            }
                            InputMonitoring::Off => {
                                "input monitor: off · software monitoring disabled · click for auto"
                            }
                        }
                        .into(),
                    })
                    .into()
                })
                .child(theme::text(monitoring_label(mode)))
        });

        div()
            .w_full()
            .h(px(16.0))
            .flex()
            .items_center()
            .gap(px(2.0))
            .min_w_0()
            .children([input_picker, output_picker])
            .children(monitor_button)
    }

    /// Stacked Console I/O section (`in` source picker, direct
    /// `in | auto | off` monitoring bar, and `out` destination picker).
    pub(super) fn build_console_io_section(
        &mut self,
        project: &Project,
        revision: u64,
        track: &Track,
        cx: &mut Context<Self>,
    ) -> Div {
        let track_id = track.id();
        let generation = self.project_generation;
        let epoch = (generation, revision);
        if self.tracks.io.input_bounds_epoch != Some(epoch) {
            self.tracks.io.input_bounds.clear();
            self.tracks.io.input_bounds_epoch = Some(epoch);
        }
        let input_open = self.tracks.io.menu
            == Some(TrackIoMenu {
                track: track_id,
                kind: TrackIoMenuKind::Input,
                generation,
            });
        let output_open = self.tracks.io.menu
            == Some(TrackIoMenu {
                track: track_id,
                kind: TrackIoMenuKind::Output,
                generation,
            });
        let input_label = input_picker_label(project, track);
        let output_label = output_picker_label(project, track);
        let entity = cx.entity();
        let active_theme = theme::ActiveTheme::get(cx);
        let border_color = rgb(theme::control_style(active_theme).border);
        let surface = rgb(theme::color_in(
            active_theme,
            theme::PaletteRole::Background,
        ));
        let active_bg = rgb(theme::color_in(active_theme, theme::PaletteRole::Raised));
        let text_color = rgb(theme::color_in(active_theme, theme::PaletteRole::Text));
        let muted = rgb(theme::color_in(active_theme, theme::PaletteRole::Muted));

        let input_picker = div()
            .id(("console-io-in", track_id.value()))
            .on_hover(cx.listener(move |v, h: &bool, _, cx| {
                let owner = RoutingOwner::Track(track_id);
                v.hover_route(owner, owner, *h, cx);
            }))
            .debug_selector(move || format!("console-io-in-{}", track_id.value()))
            .relative()
            .w_full()
            .h(px(15.0))
            .px(px(3.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(2.0))
            .overflow_hidden()
            .rounded(px(2.0))
            .text_size(px(8.5))
            .bg(if input_open { active_bg } else { surface })
            .text_color(text_color)
            .border_1()
            .border_color(border_color)
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |view, _, window, cx| {
                cx.stop_propagation();
                view.toggle_track_io_menu(
                    TrackIoMenu {
                        track: track_id,
                        kind: TrackIoMenuKind::Input,
                        generation,
                    },
                    window,
                    cx,
                );
            }))
            .tooltip(|_, cx| {
                cx.new(|_| super::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::Identification,
                    description: theme::text("input routing · click to choose source"),
                })
                .into()
            })
            .child(div().text_color(muted).child(theme::text("in")))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(theme::text(input_label)),
            )
            .child(div().text_color(muted).child(theme::text("▾")))
            .child(
                canvas(
                    move |bounds, window, cx| {
                        let mask = window.content_mask().bounds;
                        let clipped = bounds.intersects(&mask).then(|| bounds.intersect(&mask));
                        entity.update(cx, |view, _| {
                            if view.tracks.io.input_bounds_epoch == Some(epoch) {
                                if let Some(rect) = clipped {
                                    view.tracks.io.input_bounds.insert(track_id, rect);
                                } else {
                                    view.tracks.io.input_bounds.remove(&track_id);
                                }
                            }
                        });
                    },
                    |_, _, _, _| (),
                )
                .absolute()
                .inset_0(),
            );

        let monitor_row = if track.is_group() {
            div()
                .w_full()
                .h(px(15.0))
                .flex()
                .items_center()
                .text_size(px(8.0))
                .text_color(muted)
                .child(theme::text("group bus"))
        } else {
            let current = track.input_monitoring();
            let mut row = div()
                .w_full()
                .h(px(15.0))
                .flex()
                .items_center()
                .gap(px(2.0));
            for mode in [
                InputMonitoring::In,
                InputMonitoring::Auto,
                InputMonitoring::Off,
            ] {
                let selected = current == mode;
                let (bg, fg) = if selected {
                    match mode {
                        InputMonitoring::In | InputMonitoring::Auto => (
                            theme::color_in(active_theme, theme::PaletteRole::Primary),
                            theme::readable_text(
                                theme::color_in(active_theme, theme::PaletteRole::Primary),
                                theme::color_in(active_theme, theme::PaletteRole::Background),
                            ),
                        ),
                        InputMonitoring::Off => (
                            theme::color_in(active_theme, theme::PaletteRole::Raised),
                            theme::color_in(active_theme, theme::PaletteRole::Text),
                        ),
                    }
                } else {
                    (
                        theme::color_in(active_theme, theme::PaletteRole::Background),
                        theme::color_in(active_theme, theme::PaletteRole::Muted),
                    )
                };
                let label = monitoring_label(mode);
                row = row.child(
                    div()
                        .id(ElementId::Name(
                            format!("console-io-mon-{}-{label}", track_id.value()).into(),
                        ))
                        .debug_selector(move || {
                            format!("console-io-mon-{}-{label}", track_id.value())
                        })
                        .flex_1()
                        .h_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(px(2.0))
                        .border_1()
                        .border_color(border_color)
                        .bg(rgb(bg))
                        .text_size(px(8.0))
                        .text_color(rgb(fg))
                        .cursor_pointer()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |view, _, _, cx| {
                            cx.stop_propagation();
                            if view.project_generation != generation {
                                return;
                            }
                            view.set_track_input_monitoring(track_id, mode, cx);
                        }))
                        .child(theme::text(label)),
                );
            }
            row
        };

        let output_picker = div()
            .id(("console-io-out", track_id.value()))
            .on_hover(cx.listener(move |v, h: &bool, _, cx| {
                let owner = RoutingOwner::Track(track_id);
                v.hover_route(owner, owner, *h, cx);
            }))
            .debug_selector(move || format!("console-io-out-{}", track_id.value()))
            .w_full()
            .h(px(15.0))
            .px(px(3.0))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(2.0))
            .overflow_hidden()
            .rounded(px(2.0))
            .text_size(px(8.5))
            .bg(if output_open { active_bg } else { surface })
            .text_color(text_color)
            .border_1()
            .border_color(border_color)
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |view, _, window, cx| {
                cx.stop_propagation();
                view.toggle_track_io_menu(
                    TrackIoMenu {
                        track: track_id,
                        kind: TrackIoMenuKind::Output,
                        generation,
                    },
                    window,
                    cx,
                );
            }))
            .tooltip(|_, cx| {
                cx.new(|_| super::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::Identification,
                    description: theme::text("output routing · click to choose destination"),
                })
                .into()
            })
            .child(div().text_color(muted).child(theme::text("out")))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .child(theme::text(output_label)),
            )
            .child(div().text_color(muted).child(theme::text("▾")));

        div()
            .w_full()
            .h_full()
            .px(px(4.0))
            .py(px(3.0))
            .flex()
            .flex_col()
            .justify_between()
            .gap(px(2.0))
            .child(input_picker)
            .child(monitor_row)
            .child(output_picker)
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::*;
    use gpui::{Modifiers, MouseButton, TestAppContext, VisualTestContext, size};
    use hex_project::{Created, Editor};
    use std::sync::Arc;

    #[gpui::test]
    fn track_header_io_pickers_and_monitor_toggle_dispatch_canonical_commands(
        cx: &mut TestAppContext,
    ) {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(src) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "src".into(),
            }))
            .unwrap()
        else {
            panic!("src");
        };
        let Created::Track(bus) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "bus".into(),
            }))
            .unwrap()
        else {
            panic!("bus");
        };
        let (handle, entity) = super::super::clip_drag_ui_test::editor_window(
            cx,
            editor.project().clone(),
            Arc::default(),
        );
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1100.0), px(700.0)));
        visual.run_until_parked();

        let source_marker: &str =
            Box::leak(format!("route-track-{}", src.value()).into_boxed_str());
        let bus_marker: &str = Box::leak(format!("route-track-{}", bus.value()).into_boxed_str());
        let input = visual
            .debug_bounds(Box::leak(
                format!("track-input-picker-{}", src.value()).into_boxed_str(),
            ))
            .expect("input picker bounds");
        let out_bounds = visual
            .debug_bounds(Box::leak(
                format!("track-output-picker-{}", src.value()).into_boxed_str(),
            ))
            .expect("output picker bounds");
        for picker in [input, out_bounds] {
            visual.simulate_mouse_move(picker.center(), None, Modifiers::default());
            visual.run_until_parked();
            assert!(visual.debug_bounds(source_marker).is_none());
            assert!(visual.debug_bounds("route-main").is_none());
            assert!(visual.debug_bounds(bus_marker).is_none());
        }

        // Browsing input sources should only highlight the menu row.
        visual.simulate_click(input.center(), Modifiers::default());
        visual.run_until_parked();
        let row: &str = Box::leak(format!("track-io-audio-track-{}", bus.value()).into_boxed_str());
        let candidate = visual.debug_bounds(row).expect("input source row");
        visual.simulate_mouse_move(candidate.center(), None, Modifiers::default());
        visual.run_until_parked();
        for marker in [source_marker, bus_marker, "route-main"] {
            assert!(
                visual.debug_bounds(marker).is_none(),
                "input hover painted {marker}"
            );
        }
        assert!(entity.read_with(&visual, |v, _| v.test_probes.last_enqueued_edit.is_none()));
        let hover: gpui::Background =
            rgb(theme::color_in(&visual, theme::PaletteRole::Hover)).into();
        assert!(
            visual
                .rendered_filled_quads(row)
                .iter()
                .any(|(_, fill)| *fill == hover)
        );
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();

        // Opening the menu still previews an explicit destination before committing.
        visual.simulate_mouse_down(out_bounds.center(), MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(out_bounds.center(), MouseButton::Left, Modifiers::default());
        visual.run_until_parked();

        let item_bounds = visual
            .debug_bounds(Box::leak(
                format!("track-io-out-track-{}", bus.value()).into_boxed_str(),
            ))
            .expect("output menu item bounds");
        visual.simulate_mouse_move(item_bounds.center(), None, Modifiers::default());
        visual.run_until_parked();
        assert!(visual.debug_bounds(bus_marker).is_some());
        assert!(visual.debug_bounds(source_marker).is_some());
        assert!(visual.debug_bounds("route-main").is_some());
        assert!(entity.read_with(&visual, |v, _| v.test_probes.last_enqueued_edit.is_none()));
        visual.simulate_mouse_down(
            item_bounds.center(),
            MouseButton::Left,
            Modifiers::default(),
        );
        visual.simulate_mouse_up(
            item_bounds.center(),
            MouseButton::Left,
            Modifiers::default(),
        );
        entity.update(&mut visual, |view, _| {
            assert!(matches!((view.test_probes.last_enqueued_edit).as_ref().and_then(|c| c.as_routing()).cloned(),
                Some(hex_project::RoutingCommand::SetTrackOutput {
                    track,
                    destination: TrackOutputDestination::Track(target),
                }) if track == src && target == bus
            ));
        });

        assert!(entity.read_with(&visual, |v, _| v.tracks.io.trace.is_none()));
        // 2. Monitor button cycles Auto -> In via canonical `SetTrackInputMonitoring`.
        let mon_bounds = visual
            .debug_bounds(Box::leak(
                format!("track-monitor-{}", bus.value()).into_boxed_str(),
            ))
            .expect("monitor button bounds");
        visual.simulate_mouse_down(mon_bounds.center(), MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(mon_bounds.center(), MouseButton::Left, Modifiers::default());
        entity.update(&mut visual, |view, _| {
            assert!(matches!((view.test_probes.last_enqueued_edit).as_ref().and_then(|c| c.as_routing()).cloned(),
                Some(hex_project::RoutingCommand::SetTrackInputMonitoring {
                    track,
                    mode: InputMonitoring::In,
                }) if track == bus
            ));
        });
    }

    #[gpui::test]
    fn dragging_track_header_onto_input_picker_assigns_input_without_reordering(
        cx: &mut TestAppContext,
    ) {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(audio_src) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "drums".into(),
            }))
            .unwrap()
        else {
            panic!("drums");
        };
        let Created::Track(audio_bus) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "drum bus".into(),
            }))
            .unwrap()
        else {
            panic!("drum bus");
        };
        let Created::Track(synth) = editor
            .execute(Command::from(
                hex_project::TrackCommand::InsertTrackWithDevice {
                    name: "synth".into(),
                    before_track: None,
                    slot: hex_project::TrackDeviceSlot::Instrument,
                    state: hex_project::test_instrument_state().unwrap(),
                },
            ))
            .unwrap()
        else {
            panic!("synth");
        };
        let (handle, entity) = super::super::clip_drag_ui_test::editor_window(
            cx,
            editor.project().clone(),
            Arc::default(),
        );
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1100.0), px(700.0)));
        visual.run_until_parked();

        // Drag `drums` header onto `drum bus` input picker -> AssignTrackAudioInput (not reorder!).
        let src_name = visual
            .debug_bounds(Box::leak(
                format!("track-name-{}", audio_src.value()).into_boxed_str(),
            ))
            .expect("source name bounds");
        let dst_input = visual
            .debug_bounds(Box::leak(
                format!("track-input-picker-{}", audio_bus.value()).into_boxed_str(),
            ))
            .expect("destination input bounds");
        visual.simulate_mouse_down(src_name.center(), MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(dst_input.center(), MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        visual.simulate_mouse_up(dst_input.center(), MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        entity.update(&mut visual, |view, _| {
            assert!(matches!((view.test_probes.last_enqueued_edit).as_ref().and_then(|c| c.as_routing()).cloned(),
                Some(hex_project::RoutingCommand::AssignTrackAudioInput {
                    destination,
                    source: Some(RoutingOwner::Track(source)),
                }) if destination == audio_bus && source == audio_src
            ));
            assert!(!view.track_reorder_active());
        });

        // MIDI vs audio drop compatibility and cycle/self/stale refusal checks.
        assert!(matches!(
            evaluate_track_header_input_drop(editor.project(), audio_src, synth)
                .ok()
                .as_ref()
                .and_then(Command::as_routing),
            Some(hex_project::RoutingCommand::SetMidiSource { destination, source: Some(source) })
                if *destination == synth && *source == audio_src
        ));
        assert!(evaluate_track_header_input_drop(editor.project(), audio_src, audio_src).is_err());

        // Cyclic drop is refused cleanly with zero mutation.
        editor
            .execute(Command::from(hex_project::RoutingCommand::SetTrackOutput {
                track: audio_bus,
                destination: TrackOutputDestination::Track(audio_src),
            }))
            .unwrap();
        assert!(evaluate_track_header_input_drop(editor.project(), audio_src, audio_bus).is_err());
    }

    #[gpui::test]
    fn track_io_menu_blocks_selection_delete_and_yields_playback_overlay(cx: &mut TestAppContext) {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "lead".into(),
            }))
            .unwrap()
        else {
            panic!("lead");
        };
        let (handle, entity) = super::super::clip_drag_ui_test::editor_window(
            cx,
            editor.project().clone(),
            Arc::default(),
        );
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1100.0), px(700.0)));
        visual.run_until_parked();

        // Select the track and confirm baseline overlay state is clear.
        entity.update(&mut visual, |view, cx| {
            view.selected_track = Some(track);
            assert_eq!(view.active_overlay_kind(), None);
            assert!(!view.has_blocking_overlay());
            assert!(!view.has_foreground_overlay());
            assert!(!view.selection_delete_blocked());
            cx.notify();
        });
        visual.run_until_parked();

        // Open the Track I/O output picker menu.
        let out_bounds = visual
            .debug_bounds(Box::leak(
                format!("track-output-picker-{}", track.value()).into_boxed_str(),
            ))
            .expect("output picker bounds");
        visual.simulate_mouse_down(out_bounds.center(), MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(out_bounds.center(), MouseButton::Left, Modifiers::default());
        visual.run_until_parked();

        entity.update(&mut visual, |view, cx| {
            assert_eq!(
                view.active_overlay_kind(),
                Some(super::super::ActiveOverlayKind::TrackIoMenu)
            );
            assert!(view.has_blocking_overlay());
            assert!(view.has_foreground_overlay());
            assert!(!view.uses_sibling_playback_overlay());
            assert!(view.selection_delete_blocked());
            assert!(!view.track_view_change_available(cx));
        });

        // Pressing Backspace/Delete while Track I/O menu is open must NOT delete the track.
        visual.simulate_keystrokes("backspace");
        visual.run_until_parked();
        entity.read_with(&visual, |view, _| {
            assert!(view.tracks.io.menu.is_some());
            assert!(
                view.test_probes.last_enqueued_edit.is_none(),
                "backspace must not enqueue delete while track I/O menu is open: {:?}",
                view.test_probes.last_enqueued_edit
            );
            assert_eq!(view.state.as_ref().unwrap().project.tracks().len(), 1);
        });
    }

    #[gpui::test]
    fn track_io_and_send_menus_block_arrangement_input_dismiss_outside_and_clear_on_mode_switch(
        cx: &mut TestAppContext,
    ) {
        let mut editor = hex_project::Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "Lead".into(),
            }))
            .unwrap();
        editor
            .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
                name: "Rev".into(),
            }))
            .unwrap();
        let track = editor.project().tracks()[0].id();
        let (handle, entity) = crate::editor::rendered_test_fixture::editor_window(
            cx,
            editor.project().clone(),
            Arc::default(),
        );
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1200.0), px(720.0)));
        visual.update(|window, _| window.activate_window());
        entity.update(&mut visual, |view, cx| {
            view.mode = EditorMode::Arrangement;
            view.selected_track = Some(track);
            cx.notify();
        });
        visual.run_until_parked();

        // Open Track I/O output menu and verify overlay guards cover range/scrub/wheel/paste.
        let out_bounds = visual
            .debug_bounds(Box::leak(
                format!("track-output-picker-{}", track.value()).into_boxed_str(),
            ))
            .expect("output picker bounds");
        visual.simulate_mouse_down(out_bounds.center(), MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(out_bounds.center(), MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        let menu_bounds = visual
            .debug_bounds("track-io-menu")
            .expect("io menu bounds");
        entity.update_in(&mut visual, |view, window, cx| {
            assert!(view.tracks.io.menu.is_some());
            assert!(!view.range_input_available());
            assert!(!view.paste_in_place(window, cx));
            assert!(!view.zoom_piano_wheel_at([0.0, 0.0, 200.0, 100.0], 50.0, 120.0));
            assert!(!view.zoom_piano_pitch_wheel_at([0.0, 0.0, 200.0, 100.0], 50.0, 120.0));
        });

        // Clicking an enabled item inside track-io-menu executes it without starting a time selection.
        let item_bounds = visual
            .debug_bounds("track-io-out-main")
            .expect("main output item");
        visual.simulate_mouse_down(
            item_bounds.center(),
            MouseButton::Left,
            Modifiers::default(),
        );
        visual.simulate_mouse_up(
            item_bounds.center(),
            MouseButton::Left,
            Modifiers::default(),
        );
        visual.run_until_parked();
        entity.read_with(&visual, |view, _| {
            assert!(view.tracks.io.menu.is_none());
            assert!(view.interaction.time_selection.is_none());
            assert!(view.interaction.time_selection_gesture.is_none());
        });

        // Re-open Track I/O menu and click outside over the Arrangement lane -> dismisses without selecting.
        visual.simulate_mouse_down(out_bounds.center(), MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(out_bounds.center(), MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        let outside = gpui::point(
            (menu_bounds.left() - px(80.0)).max(px(20.0)),
            menu_bounds.top() + px(20.0),
        );
        visual.simulate_mouse_down(outside, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(outside, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        entity.read_with(&visual, |view, _| {
            assert!(
                view.tracks.io.menu.is_none(),
                "clicking outside track-io-menu must dismiss it"
            );
            assert!(
                view.interaction.time_selection.is_none()
                    && view.interaction.time_selection_gesture.is_none(),
                "outside click must not start an Arrangement time selection"
            );
        });

        // Mode switch clears tracks.io.menu.
        visual.simulate_mouse_down(out_bounds.center(), MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(out_bounds.center(), MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        entity.update(&mut visual, |view, cx| {
            assert!(view.tracks.io.menu.is_some());
            view.set_mode(EditorMode::Session);
            assert!(
                view.tracks.io.menu.is_none(),
                "set_mode must clear open tracks.io.menu"
            );
            view.set_mode(EditorMode::Arrangement);
            cx.notify();
        });
        visual.run_until_parked();

        // Opening return-send-menu clears any open tracks.io.menu and dismisses on outside click.
        entity.update(&mut visual, |view, cx| {
            view.session_grid.send_menu_track = Some(track);
            cx.notify();
        });
        visual.run_until_parked();
        let send_bounds = visual
            .debug_bounds(Box::leak(
                format!("return-send-menu-{}", track.value()).into_boxed_str(),
            ))
            .expect("return send menu bounds");
        let send_outside = gpui::point(px(10.0), send_bounds.bottom() + px(80.0));
        visual.simulate_mouse_down(send_outside, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(send_outside, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        entity.read_with(&visual, |view, _| {
            assert!(
                view.session_grid.send_menu_track.is_none(),
                "clicking outside return-send-menu must dismiss it"
            );
            assert!(view.interaction.time_selection.is_none());
            assert!(view.interaction.time_selection_gesture.is_none());
        });
    }

    #[gpui::test]
    fn track_io_and_send_menus_block_workspace_shortcuts_and_dismiss_on_escape(
        cx: &mut TestAppContext,
    ) {
        cx.update(super::super::bind_editor_keys);
        let mut editor = hex_project::Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "lead".into(),
            }))
            .unwrap()
        else {
            panic!("lead");
        };
        editor
            .execute(Command::from(hex_project::TrackCommand::AddReturnTrack {
                name: "reverb".into(),
            }))
            .unwrap();
        let ret = editor.project().return_tracks()[0].id();
        let (handle, entity) = super::super::clip_drag_ui_test::editor_window(
            cx,
            editor.project().clone(),
            Arc::default(),
        );
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1100.0), px(700.0)));
        visual.run_until_parked();

        entity.update(&mut visual, |view, cx| {
            view.selected_track = Some(track);
            cx.notify();
        });
        visual.update(|window, cx| entity.read_with(cx, |view, _| view.focus.focus(window)));
        visual.run_until_parked();

        // 1. Open TrackIoMenu: workspace shortcuts ('t', RemoveTrack) must not bleed through; Escape dismisses.
        let out_bounds = visual
            .debug_bounds(Box::leak(
                format!("track-output-picker-{}", track.value()).into_boxed_str(),
            ))
            .expect("output picker bounds");
        visual.simulate_mouse_down(out_bounds.center(), MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(out_bounds.center(), MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        visual.simulate_keystrokes("t");
        visual.update(|window, cx| window.dispatch_action(Box::new(super::super::RemoveTrack), cx));
        visual.run_until_parked();
        entity.read_with(&visual, |view, _| {
            assert!(view.tracks.io.menu.is_some());
            assert!(view.test_probes.last_enqueued_edit.is_none());
            assert_eq!(view.state.as_ref().unwrap().project.tracks().len(), 1);
        });
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
        entity.read_with(&visual, |view, _| {
            assert!(
                view.tracks.io.menu.is_none(),
                "Escape must dismiss open TrackIoMenu"
            );
        });

        // 2. Open SendMenu: workspace shortcuts ('t', RemoveTrack) blocked; Escape dismisses even with idle send slider focused.
        entity.update(&mut visual, |view, cx| {
            view.session_grid.send_menu_track = Some(track);
            cx.notify();
        });
        visual.run_until_parked();
        visual.simulate_keystrokes("t");
        visual.update(|window, cx| window.dispatch_action(Box::new(super::super::RemoveTrack), cx));
        visual.run_until_parked();
        entity.read_with(&visual, |view, _| {
            assert_eq!(view.session_grid.send_menu_track, Some(track));
            assert!(view.test_probes.last_enqueued_edit.is_none());
            assert_eq!(view.state.as_ref().unwrap().project.tracks().len(), 1);
        });
        // Click the send slider inside SendMenu (entering text edit), press Escape once to
        // cancel text edit (keeping SendMenu open), then press Escape again while idle to dismiss SendMenu.
        let send_slider = visual
            .debug_bounds(Box::leak(
                format!("return-send-{}-{}-slider", track.value(), ret.value()).into_boxed_str(),
            ))
            .expect("return send slider bounds");
        visual.simulate_mouse_down(
            send_slider.center(),
            MouseButton::Left,
            Modifiers::default(),
        );
        visual.simulate_mouse_up(
            send_slider.center(),
            MouseButton::Left,
            Modifiers::default(),
        );
        visual.run_until_parked();
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
        entity.read_with(&visual, |view, _| {
            assert_eq!(
                view.session_grid.send_menu_track,
                Some(track),
                "first Escape cancels active send text edit without dismissing SendMenu"
            );
        });
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
        entity.read_with(&visual, |view, _| {
            assert!(
                view.session_grid.send_menu_track.is_none(),
                "Escape on an idle send NumericControl must dismiss SendMenu"
            );
        });
    }

    #[gpui::test]
    fn track_io_menu_keeps_full_row_height_with_many_tracks_and_fuzzy_searches_by_typing(
        cx: &mut TestAppContext,
    ) {
        cx.update(crate::editor::bind_editor_keys);
        let mut editor = hex_project::Editor::new(Project::new(48_000).unwrap(), 64).unwrap();
        let mut ids = Vec::new();
        for i in 1..=25 {
            let Created::Track(id) = editor
                .execute(Command::from(hex_project::TrackCommand::AddTrack {
                    name: format!("track {i}"),
                }))
                .unwrap()
            else {
                panic!("track {i}");
            };
            ids.push(id);
        }
        let mut add_named = |name: &str| {
            let Created::Track(id) = editor
                .execute(Command::from(hex_project::TrackCommand::AddTrack {
                    name: name.into(),
                }))
                .unwrap()
            else {
                panic!("{name}");
            };
            id
        };
        let bass_id = add_named("bass synth");
        let vocal_id = add_named("vocal lead");
        let target_track = ids[2];

        let (handle, entity) = crate::editor::rendered_test_fixture::editor_window(
            cx,
            editor.project().clone(),
            Arc::default(),
        );
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1200.0), px(720.0)));
        visual.update(|window, _| window.activate_window());
        entity.update(&mut visual, |view, cx| {
            view.mode = EditorMode::Arrangement;
            view.selected_track = Some(target_track);
            cx.notify();
        });
        visual.run_until_parked();

        // Open audio input dropdown on track 3 with 27 total tracks.
        let in_bounds = visual
            .debug_bounds(Box::leak(
                format!("track-input-picker-{}", target_track.value()).into_boxed_str(),
            ))
            .expect("input picker bounds");
        visual.simulate_click(in_bounds.center(), Modifiers::default());
        visual.run_until_parked();

        let menu_bounds = visual
            .debug_bounds("track-io-menu")
            .expect("track-io-menu bounds");
        let list_bounds = visual
            .debug_bounds("track-io-menu-list")
            .expect("track-io-menu-list bounds");
        assert!(
            menu_bounds.size.height <= px(280.5),
            "long track menu must stay bounded and scroll, got {:?}",
            menu_bounds.size.height
        );

        // Regression: rows must never shrink vertically when many tracks exist.
        let ext_row = visual
            .debug_bounds("track-io-audio-none")
            .expect("ext. in row");
        let first_row = visual
            .debug_bounds(Box::leak(
                format!("track-io-audio-track-{}", ids[0].value()).into_boxed_str(),
            ))
            .expect("first track row");
        let vocal_selector: &'static str =
            Box::leak(format!("track-io-audio-track-{}", vocal_id.value()).into_boxed_str());
        let bass_selector: &'static str =
            Box::leak(format!("track-io-audio-track-{}", bass_id.value()).into_boxed_str());
        let vocal_row_before = visual.debug_bounds(vocal_selector).expect("vocal row");
        assert_eq!(ext_row.size.height, px(20.0));
        assert_eq!(first_row.size.height, px(20.0));
        assert_eq!(vocal_row_before.size.height, px(20.0));
        assert!(
            !list_bounds.contains(&vocal_row_before.center()),
            "last track should start below the scroll viewport before typing"
        );

        // Typing "vl" selects and scrolls "vocal lead" into view.
        visual.simulate_keystrokes("v");
        visual.simulate_keystrokes("l");
        visual.run_until_parked();
        assert!(visual.debug_bounds("track-io-menu-search").is_some());
        let list_after_search = visual
            .debug_bounds("track-io-menu-list")
            .expect("list bounds after search");
        let vocal_row = visual.debug_bounds(vocal_selector).expect("vocal row");
        let marker = visual
            .debug_bounds("track-io-menu-highlighted-marker")
            .expect("highlighted marker on fuzzy match");
        assert!(
            vocal_row.contains(&marker.center()),
            "fuzzy query 'vl' must highlight vocal lead: row={vocal_row:?} marker={marker:?}"
        );
        assert!(
            list_after_search.contains(&vocal_row.center()),
            "fuzzy match must scroll into view: list={list_after_search:?} row={vocal_row:?}"
        );
        entity.read_with(&visual, |view, _| {
            assert_eq!(
                view.state.as_ref().unwrap().project.tracks().len(),
                27,
                "typing in dropdown must not trigger workspace shortcuts"
            );
            assert!(view.test_probes.last_enqueued_edit.is_none());
        });

        // Non-matching query must not commit an arbitrary item on Enter.
        visual.simulate_keystrokes("z");
        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
        entity.read_with(&visual, |view, _| {
            assert!(view.tracks.io.menu.is_some());
            assert!(view.test_probes.last_enqueued_edit.is_none());
        });

        // Backspace clears back and typing "bass" selects "bass synth", Enter commits the route.
        visual.simulate_keystrokes("backspace");
        visual.simulate_keystrokes("backspace");
        visual.simulate_keystrokes("backspace");
        for key in ["b", "a", "s", "s"] {
            visual.simulate_keystrokes(key);
        }
        visual.run_until_parked();
        let bass_row = visual.debug_bounds(bass_selector).expect("bass row");
        let marker = visual
            .debug_bounds("track-io-menu-highlighted-marker")
            .expect("highlighted marker on bass synth");
        assert!(bass_row.contains(&marker.center()));
        assert!(list_after_search.contains(&bass_row.center()));

        visual.simulate_keystrokes("enter");
        visual.run_until_parked();
        entity.read_with(&visual, |view, _| {
            assert!(view.tracks.io.menu.is_none());
            assert!(
                matches!(
                    view.test_probes.last_enqueued_edit.as_ref(),
                    Some(Command::Routing(cmd))
                        if matches!(
                            cmd.as_ref(),
                            hex_project::RoutingCommand::AssignTrackAudioInput {
                                destination,
                                source: Some(RoutingOwner::Track(source)),
                            } if *destination == target_track && *source == bass_id
                        )
                ),
                "expected AssignTrackAudioInput for bass synth, got {:?}",
                view.test_probes.last_enqueued_edit
            );
        });
    }
}
