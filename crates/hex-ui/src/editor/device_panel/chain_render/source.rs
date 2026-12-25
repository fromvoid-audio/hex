//! Outline around an instrument and the effects that belong to it.
use super::*;

fn source_housing_element() -> Div {
    div()
        .debug_selector(|| "source-chain-housing".into())
        .relative()
        .flex()
        .flex_shrink_0()
}

pub(in crate::editor) fn finish_source_housing(
    theme: impl theme::ThemeSource,
    cards: Vec<gpui::AnyElement>,
) -> Div {
    // Only draw a grouping outline when the source actually contains multiple
    // cards, and paint it behind the cards (before card children) with matching
    // corner radius so it never clips a card's selection border or wraps a
    // lone instrument's meter strip.
    let mut group = source_housing_element();
    if cards.len() > 1 {
        group = group.child(
            div()
                .debug_selector(|| "source-chain-housing-outline".into())
                .absolute()
                .top_0()
                .bottom_0()
                .left_0()
                .right(px(DEVICE_CHAIN_PADDING))
                .rounded(px(hex_widgets::DEVICE_CORNER_RADIUS))
                .border_1()
                .border_color(rgb(theme::color_in(theme, theme::PaletteRole::Border))),
        );
    }
    group.children(cards)
}
