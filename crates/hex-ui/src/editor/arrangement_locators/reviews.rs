//! A draft stays separate from project state. The original L bookmark survives
//! rejection and is retired only on the matching installed edit.
use super::*;
use hex_project::{LocatorReview, SectionCommand};

pub(super) struct Draft {
    generation: u64,
    revision: u64,
    frame: u64,
    expected: Option<LocatorId>,
    input: Entity<hex_widgets::TextInput>,
    resolved: bool,
    _blur: Subscription,
}
pub(super) struct Promotion {
    pub(super) receipt: Receipt,
    frame: u64,
    review: LocatorReview,
}
impl Promotion {
    pub(super) fn matches(&self, c: &Command) -> bool {
        self.receipt.is_queued()
            && matches!(
                c.as_section(),
                Some(SectionCommand::SetLocatorReview { frame, review: Some(r), .. })
                    if *frame == self.frame && r == &self.review
            )
    }
}
impl Locators {
    pub(super) fn observe_promotion(&mut self, generation: u64, event: &Event) {
        let Some(p) = &mut self.promotion else { return };
        let result = p.receipt.observe(
            generation,
            event.project_replaced,
            event.request_complete && !event.plugin_parameter_observation,
        );
        if result == Disposition::Waiting {
            return;
        }
        if result == Disposition::Terminal
            && event.error.is_none()
            && event
                .state
                .project
                .arrangement_locators()
                .iter()
                .any(|l| l.frame() == p.frame && l.review() == Some(&p.review))
        {
            self.review_frames.remove(&p.frame);
        }
        self.promotion = None;
    }
}
impl Draft {
    pub(super) fn current(&self, v: &EditorView) -> bool {
        self.generation == v.project_generation
            && v.mode == EditorMode::Arrangement
            && v.state
                .as_ref()
                .is_some_and(|s| s.revision == self.revision)
    }
}
impl EditorView {
    pub(super) fn begin_review(&mut self, frame: u64, w: &mut Window, cx: &mut Context<Self>) {
        if !self.locator_edit_available() || self.mode != EditorMode::Arrangement {
            return;
        }
        let Some(s) = self.state.as_ref() else { return };
        let loc = s
            .project
            .arrangement_locators()
            .iter()
            .find(|l| l.frame() == frame);
        if loc.is_none() && !self.timeline_nav.locators.review_frames.contains(&frame) {
            return;
        }
        let note = loc.and_then(|l| l.review());
        let input = cx.new(|cx| browser_input::review(note.map_or("", |r| r.text.as_str()), cx));
        let focus = input.read(cx).focus_handle().clone();
        let blur = cx.on_blur(&focus, w, |view, _, cx| {
            view.commit_review(cx);
        });
        self.timeline_nav.locators.review = Some(Draft {
            generation: self.project_generation,
            revision: s.revision,
            frame,
            expected: loc.map(|l| l.id()),
            input,
            resolved: note.is_some_and(|r| r.resolved),
            _blur: blur,
        });
        focus.focus(w);
        cx.notify();
    }

    pub(super) fn commit_review(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(draft) = self.timeline_nav.locators.review.take() else {
            return true;
        };
        cx.notify();
        if !draft.current(self) {
            return true;
        }
        let text = draft.input.read(cx).text().trim().to_owned();
        if text.chars().any(char::is_control)
            || !self.locator_edit_available()
            || self.audio_publication_pending()
        {
            self.error = Some(
                if text.chars().any(char::is_control) {
                    "enter a single line for the review"
                } else {
                    "waiting for the previous edit · press enter to retry"
                }
                .into(),
            );
            self.timeline_nav.locators.review = Some(draft);
            return false;
        }
        let old = draft.expected.and_then(|id| {
            self.state
                .as_ref()?
                .project
                .arrangement_locator(id)?
                .review()
        });
        let review = (!text.is_empty()).then_some(LocatorReview {
            text,
            resolved: draft.resolved,
        });
        let frame = draft.frame;
        if review.as_ref() == old {
            if review.is_some() {
                self.edit_markers(|frames| {
                    frames.remove(&frame);
                });
            }
            return true;
        }
        if let Some(note) = &review
            && self.timeline_nav.locators.review_frames.contains(&frame)
        {
            self.timeline_nav.locators.promotion = Some(Promotion {
                receipt: Receipt::new(self.project_generation),
                frame,
                review: note.clone(),
            });
        }
        let command = SectionCommand::SetLocatorReview {
            frame,
            expected: draft.expected,
            review,
        };
        if !self.enqueue(Request::Edit(command.into())) {
            self.timeline_nav.locators.promotion = None;
            self.timeline_nav.locators.review = Some(draft);
            return false;
        }
        true
    }

    pub(super) fn review_strip(&self, cx: &mut Context<Self>) -> Option<Div> {
        let edit = self.timeline_nav.locators.review.as_ref()?;
        let active = theme::ActiveTheme::get(cx);
        let text = rgb(theme::color_in(active, theme::PaletteRole::WarmAccent));
        Some(
            div()
                .flex()
                .h(px(HEIGHT))
                .items_center()
                .gap_2()
                .px_2()
                .text_size(px(11.))
                .text_color(text)
                .child(theme::text("review"))
                .child(
                    div()
                        .key_context("hex_clip_name")
                        .flex_1()
                        .min_w_0()
                        .child(edit.input.clone()),
                )
                .child(
                    div()
                        .id("review-toggle")
                        .debug_selector(|| "review-toggle".into())
                        .cursor_pointer()
                        .child(theme::text(if edit.resolved {
                            "[x] resolved"
                        } else {
                            "[ ] resolved"
                        }))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|v, _, w, cx| {
                                w.prevent_default();
                                if let Some(draft) = &mut v.timeline_nav.locators.review {
                                    draft.resolved = !draft.resolved;
                                    draft.input.read(cx).focus_handle().focus(w);
                                    cx.notify();
                                }
                                cx.stop_propagation();
                            }),
                        ),
                )
                .child(theme::text("enter to save · esc to cancel")),
        )
    }
}
