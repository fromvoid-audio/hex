//! Compact canonical Main track mixer controls. All musical changes stay on the actor.
use super::EditorView;
use gpui::{Context, Div, div, prelude::*, px};

impl EditorView {
    pub(super) fn main_track_controls(&mut self, cx: &mut Context<Self>) -> Div {
        div()
            .debug_selector(|| "main-track-controls".into())
            .w(px(110.0))
            .h(px(18.0))
            .flex()
            .items_center()
            .child(self.main_volume(cx))
    }
}
