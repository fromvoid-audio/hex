//! Pure device-panel drop-bounds geometry.
use gpui::{Bounds, Pixels};

pub(super) fn pointer_within_visible_device_drop_bounds(
    pointer: &gpui::Point<Pixels>,
    target: &Bounds<Pixels>,
    visible_chain: Option<&Bounds<Pixels>>,
) -> bool {
    target.contains(pointer) && visible_chain.is_some_and(|bounds| bounds.contains(pointer))
}

#[cfg(all(test, feature = "ui-unit-tier"))]
mod tests {
    use super::*;
    use gpui::px;

    #[test]
    fn clipped_device_card_bounds_cannot_claim_offscreen_pointer() {
        let viewport = gpui::Bounds::new(
            gpui::point(px(200.0), px(300.0)),
            gpui::size(px(400.0), px(100.0)),
        );
        let clipped_card = gpui::Bounds::new(
            gpui::point(px(100.0), px(300.0)),
            gpui::size(px(286.0), px(100.0)),
        );
        let inside_both = gpui::point(px(250.0), px(330.0));
        let offscreen_card_area = gpui::point(px(150.0), px(330.0));
        let outside_rail = gpui::point(px(250.0), px(420.0));

        assert!(pointer_within_visible_device_drop_bounds(
            &inside_both,
            &clipped_card,
            Some(&viewport),
        ));
        assert!(!pointer_within_visible_device_drop_bounds(
            &offscreen_card_area,
            &clipped_card,
            Some(&viewport),
        ));
        assert!(!pointer_within_visible_device_drop_bounds(
            &outside_rail,
            &clipped_card,
            Some(&viewport),
        ));
    }
}
