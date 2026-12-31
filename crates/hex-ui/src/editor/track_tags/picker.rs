//! Compact, track-scoped picker. Only committed assignments affect header paint.
use super::*;
use gpui::{AppContext, Entity, PathBuilder, canvas, uniform_list};
use hex_project::{ElementColor, TrackCommand};
use hex_session::service::Request;
use hex_widgets::TextInput;

pub(super) struct Picker {
    track: TrackId,
    generation: u64,
    revision: u64,
    input: Entity<TextInput>,
    color: ElementColor,
    choices: Vec<TrackTag>,
    error: Option<&'static str>,
}

fn triangle(ink: u32, length: f32, left: bool) -> Div {
    div()
        .absolute()
        .top_0()
        .when_else(left, |el| el.left_0(), |el| el.right_0())
        .size(px(length))
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    let mut path = PathBuilder::fill();
                    path.move_to(bounds.origin);
                    path.line_to(bounds.top_right());
                    path.line_to(if left {
                        bounds.bottom_left()
                    } else {
                        bounds.bottom_right()
                    });
                    path.close();
                    if let Ok(path) = path.build() {
                        window.paint_path(path, rgb(ink));
                    }
                },
            )
            .size_full(),
        )
}

impl EditorView {
    pub(super) fn tag_color(&self, tag: &TrackTag) -> ElementColor {
        self.state
            .as_ref()
            .and_then(|state| state.project.tag_colors().get(tag))
            .copied()
            .unwrap_or_else(|| tag_element_color(tag))
    }

    pub(in crate::editor) fn track_tag_corner(
        &self,
        track: &Track,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let id = track.id();
        let left = self.mode == crate::editor::EditorMode::Session;
        let theme = theme::ActiveTheme::get(cx);
        let tag = track.tags().first();
        let edge = theme.color(theme::PaletteRole::Background);
        let color = tag.map_or(theme.color(theme::PaletteRole::Muted), |tag| {
            theme::element_colors(theme, self.tag_color(tag)).accent
        });
        let hint = tag.map_or_else(
            || "tag track".to_owned(),
            |tag| {
                format!(
                    shortcut!(
                        "{} · click to edit · right click to select or filter · shift adds · ",
                        cmd,
                        " toggles"
                    ),
                    tag.as_str()
                )
            },
        );
        let tag = tag.cloned();
        div()
            .id(("track-tag-corner", id.value()))
            .debug_selector(move || format!("track-tag-corner-{}", id.value()))
            .absolute()
            .top_0()
            .when_else(left, |el| el.left_0(), |el| el.right_0())
            .size(px(CORNER_SIZE))
            .cursor_pointer()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .when(tag.is_some(), |corner| {
                corner.on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        view.open_track_tag_choices(id, event.position, window, cx);
                    }),
                )
            })
            .on_click(
                cx.listener(move |view, event: &gpui::ClickEvent, window, cx| {
                    cx.stop_propagation();
                    let modifiers = event.modifiers();
                    if let Some(tag) = &tag
                        && (modifiers.shift || modifiers.secondary())
                    {
                        view.select_tag_tracks(tag, modifiers, Some(id), window, cx);
                    } else {
                        view.open_tag_picker(id, window, cx);
                    }
                }),
            )
            .tooltip(move |_, cx| {
                cx.new(|_| crate::editor::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::control("track tags"),
                    description: hint.clone().into(),
                })
                .into()
            })
            .child(triangle(edge, 13., left))
            .child(
                triangle(color, 11., left)
                    .debug_selector(move || format!("track-tag-fill-{}", id.value())),
            )
    }

    pub(super) fn open_tag_picker(
        &mut self,
        track: TrackId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !crate::editor::device_panel::finalize_controls(self, cx)
            || self.any_recording_blocks_edits()
            || !self.track_view_change_available(cx)
        {
            return;
        }
        let Some(state) = &self.state else { return };
        let Some(owner) = state.project.track(track) else {
            return;
        };
        let palette = state.project.tag_colors();
        let catalog: BTreeSet<_> = palette
            .keys()
            .chain(state.project.tracks().iter().flat_map(|t| t.tags()))
            .collect();
        let mut choices = owner.tags().to_vec();
        choices.extend(
            catalog
                .into_iter()
                .filter(|tag| !owner.has_tag(tag))
                .cloned(),
        );
        let mut counts = [0usize; ElementColor::TRACK_CHOICES.len()];
        let slots = ElementColor::TRACK_CHOICES;
        for tag in &choices {
            let color = self.tag_color(tag);
            if let Some(i) = slots.iter().position(|&slot| slot == color) {
                counts[i] += 1;
            }
        }
        let color = slots
            .into_iter()
            .zip(counts)
            .min_by_key(|(_, n)| *n)
            .map_or(ElementColor::Red, |(color, _)| color);
        let input = cx.new(crate::editor::browser_input::track_tag_name);
        input.read(cx).focus_handle().focus(window);
        self.timeline_nav.track_tags.picker = Some(Picker {
            track,
            generation: self.project_generation,
            revision: state.revision,
            input,
            color,
            choices,
            error: None,
        });
        cx.notify();
    }

    pub(in crate::editor) fn tag_picker_open(&self) -> bool {
        self.timeline_nav.track_tags.picker.is_some()
    }

    pub(in crate::editor) fn close_tag_picker(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.timeline_nav.track_tags.picker = None;
        self.focus.focus(window);
        cx.notify();
    }

    pub(in crate::editor) fn tag_picker_key(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event.keystroke.key.as_str() {
            "escape" => self.close_tag_picker(window, cx),
            "enter" if !event.is_held => self.pick_tag(None, window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn pick_tag(&mut self, row: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(picker) = &self.timeline_nav.track_tags.picker else {
            return;
        };
        let track = picker.track;
        let Some(state) = self.state.as_ref().filter(|s| {
            s.revision == picker.revision && self.project_generation == picker.generation
        }) else {
            self.close_tag_picker(window, cx);
            return;
        };
        let Some(owner) = state.project.track(track) else {
            return;
        };
        let tag = if let Some(row) = row {
            let Some(tag) = picker.choices.get(row) else {
                return;
            };
            tag.clone()
        } else {
            let Ok(tag) = TrackTag::new(picker.input.read(cx).text().trim()) else {
                self.tag_picker_error("enter 1–32 characters without commas", cx);
                return;
            };
            tag
        };
        let command = if owner.tags() == std::slice::from_ref(&tag) {
            if row.is_none() {
                self.tag_picker_error("this track already has that tag", cx);
                return;
            }
            TrackCommand::SetTrackTags {
                track,
                tags: Vec::new(),
            }
        } else {
            let color = if picker.choices.contains(&tag) {
                self.tag_color(&tag)
            } else {
                picker.color
            };
            TrackCommand::AssignTrackTag { track, tag, color }
        };
        if !self.edit_blocked_outside_request_queue()
            && self.enqueue_device_barrier(Request::Edit(command.into()))
        {
            self.close_tag_picker(window, cx);
        } else {
            self.tag_picker_error("could not update tags · try again", cx);
        }
    }

    fn tag_picker_error(&mut self, error: &'static str, cx: &mut Context<Self>) {
        if let Some(picker) = &mut self.timeline_nav.track_tags.picker {
            picker.error = Some(error);
        }
        cx.notify();
    }

    pub(in crate::editor) fn tag_picker_overlay(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let picker = self.timeline_nav.track_tags.picker.as_ref()?;
        let theme = theme::ActiveTheme::get(cx);
        let style = theme::control_style(theme);
        let track = picker.track;
        let owner = self.state.as_ref()?.project.track(track)?;
        let hint = if owner.tags().len() > 1 {
            "choose one to replace all previous tags"
        } else {
            "choose one · click the selected tag to clear"
        };
        let mut swatches = div().flex().gap(px(7.)).items_center();
        for (index, color) in ElementColor::TRACK_CHOICES.into_iter().enumerate() {
            swatches = swatches.child(
                div()
                    .id(("track-tag-color", index))
                    .debug_selector(move || format!("track-tag-color-{}", index + 1))
                    .size(px(18.))
                    .rounded_full()
                    .cursor_pointer()
                    .bg(rgb(theme::element_colors(theme, color).accent))
                    .when(color == picker.color, |el| {
                        el.border_2().border_color(rgb(style.text))
                    })
                    .on_click(cx.listener(move |view, _, window, cx| {
                        if let Some(p) = &mut view.timeline_nav.track_tags.picker {
                            p.color = color;
                            p.input.read(cx).focus_handle().focus(window);
                            cx.notify();
                        }
                    })),
            );
        }
        let count = picker.choices.len();
        let rows = uniform_list(
            "track-tag-list",
            count,
            cx.processor(move |view, range: std::ops::Range<usize>, _, cx| {
                let Some(p) = &view.timeline_nav.track_tags.picker else {
                    return Vec::new();
                };
                let Some(owner) = view.state.as_ref().and_then(|s| s.project.track(track)) else {
                    return Vec::new();
                };
                range
                    .filter_map(|index| {
                        let tag = p.choices.get(index)?;
                        let checked = owner.has_tag(tag);
                        let color = theme::element_colors(theme, view.tag_color(tag)).accent;
                        Some(
                            div()
                                .id(("track-tag-row", index))
                                .debug_selector(move || format!("track-tag-row-{index}"))
                                .h(px(26.))
                                .px(px(6.))
                                .flex()
                                .gap(px(8.))
                                .items_center()
                                .cursor_pointer()
                                .rounded(px(3.))
                                .hover(|el| el.bg(rgb(style.raised)))
                                .child(div().size(px(10.)).rounded_full().bg(rgb(color)))
                                .child(div().flex_1().truncate().child(theme::text(tag.as_str())))
                                .child(theme::text(if checked { "✓" } else { "" }))
                                .on_click(cx.listener(move |view, _, window, cx| {
                                    view.pick_tag(Some(index), window, cx)
                                })),
                        )
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .h(px(count.min(8) as f32 * 26.));
        let card =
            div()
                .w(px(306.))
                .p(px(12.))
                .rounded(px(6.))
                .shadow_md()
                .bg(rgb(style.surface))
                .border_1()
                .border_color(rgb(style.border))
                .flex()
                .flex_col()
                .gap(px(9.))
                .text_xs()
                .text_color(rgb(style.text))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    div()
                        .flex()
                        .justify_between()
                        .child(theme::text("track tag"))
                        .child(
                            div()
                                .id("close-track-tags")
                                .cursor_pointer()
                                .text_color(rgb(style.muted))
                                .child(theme::text("close"))
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.close_tag_picker(window, cx)
                                })),
                        ),
                )
                .child(
                    div()
                        .debug_selector(|| "new-track-tag".into())
                        .h(px(26.))
                        .child(picker.input.clone()),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(swatches)
                        .child(
                            hex_widgets::action(theme::text("+ add"), theme::action_style(theme))
                                .id("add-track-tag")
                                .debug_selector(|| "add-track-tag".into())
                                .px(px(8.))
                                .h(px(23.))
                                .on_click(cx.listener(|view, _, window, cx| {
                                    view.pick_tag(None, window, cx)
                                })),
                        ),
                )
                .children(picker.error.map(|error| {
                    div()
                        .debug_selector(|| "track-tag-validation".into())
                        .text_color(rgb(style.accent))
                        .child(theme::text(error))
                }))
                .when(count > 0, |card| {
                    card.child(
                        div()
                            .pt(px(6.))
                            .border_t_1()
                            .border_color(rgb(style.border))
                            .text_color(rgb(style.muted))
                            .child(theme::text(hint)),
                    )
                    .child(rows)
                });
        Some(
            div()
                .modal_mouse()
                .id("track-tag-backdrop")
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(theme::modal_backdrop(theme))
                .key_context("hex_track_tags hex_text_editing")
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|view, _, window, cx| {
                        cx.stop_propagation();
                        view.close_tag_picker(window, cx);
                    }),
                )
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .on_scroll_wheel(|_, _, cx| cx.stop_propagation())
                .child(card)
                .into_any_element(),
        )
    }
}
