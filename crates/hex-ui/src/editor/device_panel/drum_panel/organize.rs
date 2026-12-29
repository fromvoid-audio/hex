//! Stamped pad transfers and inline naming. All keyboard and drop edits
//! use the same canonical device request as parameter changes.
use super::*;
use gpui::{Entity, Render, Window};
use hex_widgets::TextInput;
use rack::PadGroupEdit;
pub(in crate::editor::device_panel) struct Name {
    target: Target,
    input: Entity<TextInput>,
}

#[derive(Clone)]
pub(super) struct PadDrag {
    target: Target,
    name: String,
}

impl Render for PadDrag {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        hex_widgets::action_surface(theme::device_segment_style(
            theme::ActiveTheme::get(cx),
            true,
        ))
        .px(px(6.))
        .py(px(3.))
        .child(theme::text(self.name.clone()))
    }
}

pub(super) fn transfer(
    tile: Stateful<Div>,
    target: Target,
    pad: &rack::DrumRackPadSummary,
    cx: &mut Context<EditorView>,
) -> Stateful<Div> {
    let occupied = pad.occupied_type.is_some();
    tile.when(occupied, |tile| {
        tile.on_drag(
            PadDrag {
                target,
                name: pad.name.clone(),
            },
            |drag, _, _, cx| cx.new(|_| drag.clone()),
        )
    })
    .drag_over::<PadDrag>(|s, _, _, _| s.opacity(0.65))
    .on_drop(cx.listener(move |v, drag: &PadDrag, window, cx| {
        cx.stop_propagation();
        let from = drag.target;
        if from.generation != target.generation
            || from.revision != target.revision
            || from.device != target.device
        {
            v.error = Some("drop within the same unchanged drum rack".into());
            cx.notify();
            return;
        }
        if from.pad != target.pad {
            let copy = window.modifiers().alt;
            let edit = match (from.channel(v), target.channel(v)) {
                (Some((track, _)), Some(_)) => Ok(Edit::TransferChannel(track, copy)),
                (Some((track, _)), None) if !occupied => Ok(Edit::TransferChannel(track, copy)),
                (None, None) => Ok(Edit::Transfer(from.pad, copy)),
                _ => Err("choose an empty pad to move between pad types"),
            };
            if target.apply_checked(v, edit, cx)
                && let Some(grid) = v.device_panel.drum_grids.get_mut(&target.device)
            {
                grid.selection = 0;
            }
        }
    }))
}

fn finish(view: &mut EditorView, commit: bool, window: &mut Window, cx: &mut Context<EditorView>) {
    let Some(name) = view.device_panel.drum_name.take() else {
        return;
    };
    if commit {
        let value = name.input.read(cx).text().to_owned();
        name.target.apply(view, Ok(Edit::Rename(value)), cx);
    }
    view.focus.focus(window);
    cx.notify();
}

pub(super) fn accent(active: theme::ActiveTheme, color: u8) -> u32 {
    color
        .checked_sub(1)
        .and_then(|i| hex_project::ElementColor::TRACK_CHOICES.get(usize::from(i)))
        .map_or_else(
            || nested::membership_marker_color(active, 1),
            |c| theme::element_colors(active, *c).accent,
        )
}

pub(super) fn controls(
    view: &EditorView,
    target: Target,
    selected: &rack::DrumRackPadSummary,
    mask: u128,
    cx: &mut Context<EditorView>,
) -> Div {
    let mut row = div()
        .flex()
        .gap(px(3.))
        .items_center()
        .h(px(23.))
        .flex_shrink_0();
    if let Some(name) = view
        .device_panel
        .drum_name
        .as_ref()
        .filter(|n| n.target.device == target.device && n.target.pad == target.pad)
    {
        let input = name.input.clone();
        crate::editor::browser_input::restyle(&input, cx);
        row = row
            .w(px(166.))
            .key_context("hex_text_editing")
            .child(div().flex_1().min_w_0().child(input))
            .on_key_down(cx.listener(|view, ev: &gpui::KeyDownEvent, window, cx| {
                match ev.keystroke.key.as_str() {
                    "enter" => finish(view, true, window, cx),
                    "escape" => finish(view, false, window, cx),
                    _ => return,
                }
                cx.stop_propagation();
            }));
        for (label, commit) in [("ok", true), ("×", false)] {
            row = row.child(
                hex_widgets::action_surface(theme::device_segment_style(
                    theme::ActiveTheme::get(cx),
                    false,
                ))
                .id(("drum-name", u64::from(commit)))
                .px(px(4.))
                .child(theme::text(label))
                .on_click(cx.listener(move |view, _, window, cx| {
                    cx.stop_propagation();
                    finish(view, commit, window, cx);
                })),
            );
        }
        return row;
    }
    let initial = selected.name.clone();
    row = row
        .child(
            hex_widgets::action_surface(theme::device_segment_style(
                theme::ActiveTheme::get(cx),
                false,
            ))
            .id(("drum-name-open", target.device.value()))
            .h(px(23.))
            .px(px(4.))
            .flex()
            .items_center()
            .child(theme::text("name"))
            .on_click(cx.listener(move |view, _, window, cx| {
                cx.stop_propagation();
                let input = cx.new(|cx| crate::editor::browser_input::name(initial.clone(), cx));
                input.read(cx).focus_handle().focus(window);
                view.device_panel.drum_name = Some(Name { target, input });
                cx.notify();
            })),
        )
        .child(button(
            cx,
            target,
            if selected.soloed { "unsolo" } else { "solo" },
            Edit::Group(mask, PadGroupEdit::Solo(!selected.soloed)),
        ));
    let active = theme::ActiveTheme::get(cx);
    let id = target.device.value();
    let mut palette = div().flex().gap(px(2.)).items_center().justify_center();
    for color in 0..=8u8 {
        let key = format!("drum-{id}-colour-{color}");
        palette = palette.child(
            div()
                .id(ElementId::Name(key.clone().into()))
                .debug_selector(move || key.clone())
                .size(px(14.))
                .rounded(px(3.))
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .bg(rgb(accent(active, color)))
                .when(color == 0, |b| {
                    b.child(theme::text("×"))
                        .text_color(rgb(active.color(Role::Surface)))
                })
                .when(color == selected.color, |b| {
                    b.border_2().border_color(rgb(active.color(Role::Text)))
                })
                .hover(|b| b.border_1().border_color(rgb(active.color(Role::Text))))
                .on_click(cx.listener(move |v, _, _, cx| {
                    cx.stop_propagation();
                    target.apply(v, Ok(Edit::Group(mask, PadGroupEdit::Color(color))), cx);
                })),
        );
    }
    if mask.count_ones() > 1 {
        row = row.child(theme::text(format!("×{}", mask.count_ones())));
    }
    div()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(3.))
        .child(row)
        .child(palette)
}

pub(super) fn waveform(view: &EditorView, pad: &rack::DrumRackPadSummary) -> Option<Div> {
    use crate::editor::overview_waveform;
    let key = pad.sample_key?;
    let state = view.state.as_ref()?;
    let asset = state.project.assets().find(|a| a.id().value() == key)?;
    view.sampler_source_overview(asset)?;
    Some(
        overview_waveform::render(
            overview_waveform::Source::Sampler {
                table: state.source_overviews.clone(),
                asset: asset.id(),
            },
            std::rc::Rc::clone(&view.timeline_caches.overview_waveform_cache),
            None,
        )
        .h(px(8.))
        .w_full()
        .flex_shrink_0(),
    )
}
