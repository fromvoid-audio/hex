//! Edit one key at a time without requiring a second hand on the keyboard.
use super::super::*;
use super::source_controls::PanelRowCtx;
use note_snapshot_capture::note_name;
use theme::PaletteRole;

// Keep the mapping latch scoped to the mounted keyboard. The housing also
// closes when its chain changes, or the modulator strip is folded away.
#[derive(gpui::IntoElement)]
struct Keyboard {
    keys: Div,
    editor: gpui::WeakEntity<EditorView>,
    owner: (DeviceId, ModulationSourceId),
}
impl gpui::RenderOnce for Keyboard {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            keys,
            editor,
            owner,
        } = self;
        window.use_keyed_state(
            ("snapshot-board", owner.1.value()),
            cx,
            |_, cx: &mut Context<()>| {
                cx.on_release(move |_, cx| {
                    cx.defer(move |cx| {
                        let _ = editor.update(cx, |v, cx| {
                            if v.device_panel.note_snapshot_mapping == Some(owner) {
                                v.device_panel.note_snapshot_mapping = None;
                                cx.notify();
                            }
                        });
                    });
                })
                .detach();
            },
        );
        keys
    }
}

pub(super) fn controls(
    ctx: &PanelRowCtx<'_>,
    view: &EditorView,
    cx: &mut Context<EditorView>,
    source: &hex_project::Modulator,
    settings: &note_snapshots::Settings,
    key: &impl Fn(&str) -> String,
) -> Div {
    let owner = (ctx.device_id, source.id);
    let generation = ctx.generation;
    let revision = ctx.revision;
    let color = theme::ActiveTheme::get(cx);
    let accent = theme::element_colors(&*cx, source.color).accent;
    let board = &view.device_panel.note_keyboard;
    let base = board.base(owner);
    let armed = view.device_panel.note_snapshot_mapping == Some(owner);
    let selected = armed
        .then(|| note_snapshot_capture::mapping_pitch(view))
        .flatten();
    let mut keys = div().relative().flex_shrink_0().w(px(98.)).h(px(38.));
    // Draw the black keys last so the visible cap also wins hit testing.
    for (black, positions) in [
        (
            false,
            &[(0, 0), (2, 1), (4, 2), (5, 3), (7, 4), (9, 5), (11, 6)][..],
        ),
        (true, &[(1, 1), (3, 2), (6, 4), (8, 5), (10, 6)][..]),
    ] {
        for &(offset, index) in positions {
            let pitch = base + offset;
            if pitch > 127 {
                continue;
            }
            let stored = settings.snapshots.iter().any(|n| n.pitch == pitch);
            let active = selected == Some(pitch);
            let ink = if black {
                color.color(PaletteRole::Text)
            } else {
                color.color(PaletteRole::Background)
            };
            let fill = if active {
                accent
            } else if black {
                color.color(PaletteRole::Background)
            } else {
                color.color(PaletteRole::Muted)
            };
            let selector = key(&format!("key-{pitch}"));
            let x = (index as f32) * 14. - if black { 5. } else { 0. };
            keys = keys.child(
                div()
                    .id(ElementId::Name(selector.clone().into()))
                    .debug_selector(move || selector.clone())
                    .absolute()
                    .left(px(x))
                    .top_0()
                    .w(px(if black { 9. } else { 13. }))
                    .h(px(if black { 21. } else { 38. }))
                    .occlude()
                    .bg(rgb(fill))
                    .border_1()
                    .border_color(rgb(if active {
                        ink
                    } else {
                        color.color(PaletteRole::Background)
                    }))
                    .cursor_pointer()
                    .hover(move |k| k.border_color(rgb(accent)))
                    .when(stored, |k| {
                        k.child(
                            div()
                                .absolute()
                                .bottom(px(3.))
                                .left(px(2.))
                                .right(px(2.))
                                .h(px(3.))
                                .bg(rgb(if active { ink } else { accent })),
                        )
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |v, _, window, cx| {
                            cx.stop_propagation();
                            window.prevent_default();
                            if v.project_generation != generation || !finalize_controls(v, cx) {
                                return;
                            }
                            v.device_panel.mapping_source = None;
                            v.device_panel.note_snapshot_mapping = Some(owner);
                            v.device_panel
                                .note_keyboard
                                .select(owner, base, Some(pitch));
                            v.focus.focus(window);
                            cx.notify();
                        }),
                    ),
            );
        }
    }
    let mut header = div().flex().items_center().justify_between().w_full();
    for up in [false, true] {
        let next = if up {
            base.checked_add(12).filter(|b| *b <= 120)
        } else {
            base.checked_sub(12)
        };
        if up {
            header = header.child(theme::text(
                selected.map(note_name).unwrap_or_else(|| note_name(base)),
            ));
        }
        let name = if up { "octave-up" } else { "octave-down" };
        header = header.child(
            action(&*cx, key(name), theme::text(if up { "+" } else { "−" }))
                .when(next.is_none(), |a| a.opacity(0.35))
                .on_click(cx.listener(move |v, _, _, cx| {
                    cx.stop_propagation();
                    if let Some(base) = next
                        && v.project_generation == generation
                        && finalize_controls(v, cx)
                    {
                        v.device_panel.note_snapshot_mapping = None;
                        v.device_panel.note_keyboard.select(owner, base, None);
                        cx.notify();
                    }
                })),
        );
    }
    let mut controls = div()
        .flex()
        .flex_col()
        .gap(px(2.))
        .w(px(98.))
        .flex_shrink_0()
        .child(header)
        .child(Keyboard {
            owner,
            keys,
            editor: cx.entity().downgrade(),
        });
    if let Some(pitch) = selected {
        let mut tools = div().flex().items_center().flex_wrap().gap(px(2.));
        if let Some(saved) = settings
            .snapshots
            .iter()
            .find(|s| s.pitch == pitch)
            .copied()
        {
            tools =
                tools
                    .child(action(&*cx, key("copy-key"), theme::text("copy")).on_click(
                        cx.listener(move |v, _, _, cx| {
                            cx.stop_propagation();
                            if v.project_generation == generation
                                && let Some(s) = v.state.as_ref().filter(|s| s.revision == revision)
                                && let Some(device) = s.project.device(owner.0)
                            {
                                v.device_panel.note_keyboard.copy(
                                    owner,
                                    saved,
                                    device.modulation(),
                                );
                                cx.notify();
                            }
                        }),
                    ))
                    .child(ctx.button(
                        cx,
                        key("clear-key"),
                        theme::text("clear"),
                        Edit::NoteSnapshots(owner.1, NoteSnapshotsEdit::RemoveNote(pitch)),
                    ));
        }
        if let Some(snapshot) = board.paste(owner, pitch, ctx.bank) {
            tools = tools.child(ctx.button(
                cx,
                key("paste-key"),
                theme::text("paste"),
                Edit::NoteSnapshots(owner.1, NoteSnapshotsEdit::Paste(snapshot)),
            ));
        }
        controls = controls.child(tools);
    }
    controls
}
