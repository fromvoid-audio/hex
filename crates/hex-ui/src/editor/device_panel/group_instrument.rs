//! Shows where a track's notes sound when an instrument sits on its group.
use super::*;

/// The chip for a track that plays its group's instrument, or for a group whose
/// instrument is played from inside. Clicking the former selects the group.
pub(super) fn chip(
    project: &hex_project::Project,
    track: &hex_project::Track,
    cx: &mut Context<EditorView>,
) -> Option<Stateful<Div>> {
    let active_theme = theme::ActiveTheme::get(cx);
    let owner = project.group_instrument_owner(track.id());
    let (label, description) = if let Some(group) = owner.and_then(|id| project.track(id)) {
        let name = hex_session::service::text::verbatim(group.name());
        (
            format!("plays · {name}"),
            format!("notes on this track play the instrument on {name} · click to open it"),
        )
    } else if track.is_group() && track.instrument().is_some() {
        let count = project.group_instrument_players(track.id()).count();
        let tracks = if count == 1 { "track" } else { "tracks" };
        (
            format!("played by {count} {tracks}"),
            "midi tracks inside without their own instrument play this one".to_owned(),
        )
    } else {
        return None;
    };
    let background = theme::color_in(active_theme, theme::PaletteRole::Surface);
    Some(
        div()
            .id("device-group-instrument")
            .debug_selector(|| "device-group-instrument".into())
            .max_w(px(220.0))
            .min_w_0()
            .flex_shrink()
            .truncate()
            .px(px(4.0))
            .rounded(px(2.0))
            .text_xs()
            .text_color(rgb(theme::readable_text(
                background,
                theme::color_in(active_theme, theme::PaletteRole::Text),
            )))
            .tooltip(move |_, cx| {
                let description = description.clone().into();
                cx.new(|_| crate::editor::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::Identification,
                    description,
                })
                .into()
            })
            .when_some(owner, |chip, group| {
                chip.cursor_pointer()
                    .hover(move |style| {
                        style.bg(rgb(theme::color_in(
                            active_theme,
                            theme::PaletteRole::Raised,
                        )))
                    })
                    .on_click(cx.listener(move |view, _, window, cx| {
                        view.select_track(group, window);
                        cx.notify();
                    }))
            })
            .child(theme::text(label)),
    )
}
