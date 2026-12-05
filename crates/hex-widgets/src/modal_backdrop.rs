//! Reusable full-viewport modal backdrop scrim with pointer occlusion and centered layout.
//! Callers supply the themed backdrop color; `hex-widgets` owns no palette.
use gpui::{Div, ElementId, Rgba, Stateful, div, prelude::*};

/// Full-viewport absolute overlay that occludes underlying pointer hits and
/// centers its modal child. The caller provides the theme-derived `backdrop`
/// color and any dismissal or keyboard handlers.
pub fn modal_backdrop(id: impl Into<ElementId>, backdrop: Rgba) -> Stateful<Div> {
    div()
        .id(id)
        .occlude()
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(backdrop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{
        AppContext, Background, Context, Empty, Modifiers, MouseButton, Render, TestAppContext,
        VisualTestContext, Window, point, px, rgb, rgba, size,
    };
    use std::{cell::Cell, rc::Rc};

    struct BackdropFixture {
        backdrop: Rgba,
        underneath_clicks: Rc<Cell<usize>>,
        backdrop_clicks: Rc<Cell<usize>>,
        card_clicks: Rc<Cell<usize>>,
    }

    impl Render for BackdropFixture {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let underneath = self.underneath_clicks.clone();
            let backdrop_clicks = self.backdrop_clicks.clone();
            let card_clicks = self.card_clicks.clone();
            div()
                .relative()
                .size_full()
                .child(
                    div()
                        .id("underneath-surface")
                        .debug_selector(|| "underneath-surface".into())
                        .size_full()
                        .bg(rgb(0x202020))
                        .on_mouse_down(MouseButton::Left, move |_, _, _| {
                            underneath.set(underneath.get() + 1);
                        }),
                )
                .child(
                    modal_backdrop("test-modal-backdrop", self.backdrop)
                        .debug_selector(|| "test-modal-backdrop".into())
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            cx.stop_propagation();
                            backdrop_clicks.set(backdrop_clicks.get() + 1);
                        })
                        .child(
                            div()
                                .id("test-modal-card")
                                .debug_selector(|| "test-modal-card".into())
                                .w(px(160.0))
                                .h(px(80.0))
                                .bg(rgb(0x303030))
                                .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                    cx.stop_propagation();
                                    card_clicks.set(card_clicks.get() + 1);
                                }),
                        ),
                )
        }
    }

    #[gpui::test]
    fn modal_backdrop_covers_viewport_centers_card_and_occludes_underneath_hits(
        cx: &mut TestAppContext,
    ) {
        let backdrop_color = rgba(0x00000080);
        let underneath_clicks = Rc::new(Cell::new(0));
        let backdrop_clicks = Rc::new(Cell::new(0));
        let card_clicks = Rc::new(Cell::new(0));
        let bootstrap = cx.add_window(|_, _| Empty);
        let handle = *bootstrap;
        cx.update_window(handle, |_, window, cx| {
            window.replace_root(cx, |_, _| BackdropFixture {
                backdrop: backdrop_color,
                underneath_clicks: underneath_clicks.clone(),
                backdrop_clicks: backdrop_clicks.clone(),
                card_clicks: card_clicks.clone(),
            });
        })
        .unwrap();
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(400.0), px(240.0)));
        visual.run_until_parked();

        let underneath = visual.debug_bounds("underneath-surface").unwrap();
        let backdrop = visual.debug_bounds("test-modal-backdrop").unwrap();
        let card = visual.debug_bounds("test-modal-card").unwrap();

        assert_eq!(backdrop, underneath);
        assert_eq!(card.size, size(px(160.0), px(80.0)));
        assert_eq!(card.center(), backdrop.center());
        assert!(
            visual
                .rendered_filled_quads("test-modal-backdrop")
                .iter()
                .any(|(_, fill)| *fill == Background::from(backdrop_color)),
            "backdrop must paint caller-supplied Rgba color"
        );

        // Click on the backdrop outside the centered card: hits backdrop, not underneath.
        visual.simulate_click(
            backdrop.origin + point(px(12.0), px(12.0)),
            Modifiers::default(),
        );
        assert_eq!(backdrop_clicks.get(), 1);
        assert_eq!(card_clicks.get(), 0);
        assert_eq!(underneath_clicks.get(), 0);

        // Click on the centered card: hits card only.
        visual.simulate_click(card.center(), Modifiers::default());
        assert_eq!(card_clicks.get(), 1);
        assert_eq!(backdrop_clicks.get(), 1);
        assert_eq!(underneath_clicks.get(), 0);
    }
}
