//! Selection/interval zoom-fit and zoom-back camera transitions for the audio
//! event editor.

use super::*;

impl EditorView {
    fn remember_audio_fit(&mut self) {
        if self.event_context_current() {
            self.audio_detail.event.fit_back = Some(self.audio_detail.event.viewport);
            self.audio_detail.event.fit_back_negative = self.audio_detail.event.negative_pan;
        }
    }

    /// Manual fit calculation in the source root's output clock.
    pub(in crate::editor) fn fit_audio_interval(
        &mut self,
        range: (u64, u64),
        remember: bool,
    ) -> bool {
        if !self.event_context_current() {
            return false;
        }
        let Some((_, root, _)) = self.event_context() else {
            return false;
        };
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        let tempo = state.project.tempo_map();
        let bounds = content_bounds(&root);
        let Ok(first) = root.root_frame_at(editor_bounds(&root).0, tempo) else {
            return false;
        };
        let (Ok(a), Ok(b)) = (
            root.root_frame_at(range.0.clamp(bounds.0, bounds.1), tempo),
            root.root_frame_at(range.1.clamp(bounds.0, bounds.1), tempo),
        ) else {
            return false;
        };
        if a >= b {
            return false;
        }
        let window = SignedFrameViewport {
            start: i128::from(a) - i128::from(first),
            length: b - a,
        };
        if window == self.event_frame_window(&root) {
            return false;
        }
        if remember {
            self.remember_audio_fit();
        }
        self.audio_detail.event.gesture = None;
        self.store_event_camera(window)
    }

    pub(in crate::editor) fn event_zoom_back_available(&self) -> bool {
        self.event_context_current()
            && if self.audio_detail.event.source_view {
                self.audio_detail.event.source_fit_back.is_some()
            } else {
                self.audio_detail.event.fit_back.is_some()
            }
    }

    pub(in crate::editor) fn event_fit_selection(&mut self, back: bool) -> bool {
        if !self.audio_navigation_idle() {
            return false;
        }
        if self.audio_detail.event.source_view {
            return self.source_fit(back);
        }
        if !self.event_context_current() {
            return false;
        }
        let Some((_, root, _)) = self.event_context() else {
            return false;
        };
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        let Ok(first) = root.root_frame_at(editor_bounds(&root).0, state.project.tempo_map())
        else {
            return false;
        };
        let Ok(end) = root.root_frame_at(editor_bounds(&root).1, state.project.tempo_map()) else {
            return false;
        };
        let horizon = end.saturating_sub(first);
        if horizon == 0 {
            return false;
        }
        let next = if back {
            let Some(prior) = self.audio_detail.event.fit_back.take() else {
                return false;
            };
            prior
        } else {
            let range = self.audio_detail.event.range.and_then(|(a, b)| {
                let first = a
                    .min(b)
                    .clamp(content_bounds(&root).0, content_bounds(&root).1);
                let last = a
                    .max(b)
                    .clamp(content_bounds(&root).0, content_bounds(&root).1);
                (first < last).then_some((first, last))
            });
            return self.fit_audio_interval(
                range.unwrap_or((content_bounds(&root).0, content_bounds(&root).1)),
                true,
            );
        };
        self.audio_detail.event.gesture = None;
        self.audio_detail.event.viewport = next;
        self.audio_detail.event.negative_pan = if next.is_some() {
            self.audio_detail.event.fit_back_negative
        } else {
            0
        };
        true
    }
}
