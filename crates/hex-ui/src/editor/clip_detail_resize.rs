//! View-owned detail sizing. Capture survives preview collapse; cancellation
//! restores the prior open state and preferred size. Clip bodies keep 128px plus
//! the velocity lane; compact Session audio keeps its 38px row. Collapse occurs
//! below 48px (half the minimum for smaller content). No musical edit is emitted.
use super::EditorView;
use gpui::{Context, IntoElement, Window};
use hex_project::ClipId;
use hex_widgets::{SplitterEvent, SplitterGesture, SplitterInput};

pub(super) const MIN_HEIGHT: f32 = 128.0;
const COLLAPSE_HEIGHT: f32 = 48.0;

#[derive(Default)]
pub(super) struct State {
    preferred: Option<f32>,
    inspector_width: Option<f32>,
    resize: Option<Resize>,
}
struct Resize {
    gesture: SplitterGesture,
    target: Target,
    initial: f32,
    preferred: Option<f32>,
    generation: u64,
}
enum Target {
    Height,
    Inspector(ClipId),
}

pub(super) const TWO_COLUMNS: f32 = 390.;
const MIN_WIDTH: f32 = 218.;
pub(super) const DIVIDER: f32 = 4.;

fn limit_width(width: f32, available: f32) -> f32 {
    width.clamp(MIN_WIDTH, (available - DIVIDER - 320.).max(MIN_WIDTH))
}

impl State {
    pub(super) fn inspector_width(&self, available: f32, grouped: bool) -> f32 {
        // Leave the full toolbar visible by default. A deliberate drag can
        // narrow the waveform further, with horizontal scrolling for tools.
        let default = if !grouped && available >= TWO_COLUMNS + DIVIDER + 558. {
            TWO_COLUMNS
        } else {
            MIN_WIDTH
        };
        limit_width(self.inspector_width.unwrap_or(default), available)
    }

    pub(super) fn is_active(&self) -> bool {
        self.resize.is_some()
    }
    pub(super) fn preferred(&self, natural: f32, minimum: f32) -> f32 {
        self.preferred.map_or(natural, |height| height.max(minimum))
    }
}
impl EditorView {
    pub(super) fn cancel_clip_detail_resize(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(resize) = self.audio_detail.detail_resize.resize.take() else {
            return false;
        };
        match resize.target {
            Target::Height => {
                self.audio_detail.detail_resize.preferred = resize.preferred;
                self.audio_detail.clip_view_open = true;
            }
            Target::Inspector(_) => {
                self.audio_detail.detail_resize.inspector_width = resize.preferred
            }
        }
        cx.notify();
        true
    }
    pub(super) fn reconcile_clip_detail_resize(&mut self, window: &Window, cx: &mut Context<Self>) {
        if self
            .audio_detail
            .detail_resize
            .resize
            .as_ref()
            .is_some_and(|r| {
                r.generation != self.project_generation
                    || !r.gesture.matches_window(window)
                    || matches!(r.target, Target::Inspector(id) if !self.audio_detail.clip_view_open
                        || self.mode != super::EditorMode::Arrangement
                        || self.detail_audio_clip_data().map(|data| data.1) != Some(id))
                    || self.device_panel.active
                    || !self.focus.is_focused(window)
            })
        {
            self.cancel_clip_detail_resize(cx);
        }
    }
    fn resize_clip_detail(&mut self, delta: f32, window: &Window, cx: &mut Context<Self>) -> bool {
        self.reconcile_clip_detail_resize(window, cx);
        let Some(resize) = self.audio_detail.detail_resize.resize.as_ref() else {
            return false;
        };
        if let Target::Inspector(_) = resize.target {
            self.audio_detail.detail_resize.inspector_width = if delta == 0. {
                resize.preferred
            } else {
                Some(limit_width(
                    resize.initial + delta,
                    self.workspace_body_width(window),
                ))
            };
            cx.notify();
            return true;
        }
        if delta == 0.0 {
            self.audio_detail.detail_resize.preferred = resize.preferred;
            self.audio_detail.clip_view_open = true;
            cx.notify();
            return true;
        }
        let requested = resize.initial - delta;
        if !requested.is_finite() {
            return self.cancel_clip_detail_resize(cx);
        }
        let session_audio = self.mode == super::EditorMode::Session
            && self
                .session_grid
                .selected_cell
                .is_some_and(|(track, scene)| {
                    self.state.as_ref().is_some_and(|state| {
                        matches!(
                            state.project.session_cell(track, scene),
                            Some(hex_project::SessionCellContent::Audio(_))
                        )
                    })
                });
        let minimum = if session_audio {
            super::session_audio_panel::DETAIL_HEIGHT
        } else {
            MIN_HEIGHT
                + if self.midi_clip().is_some() {
                    self.midi_editor.velocity.visible_height()
                } else {
                    0.0
                }
        };
        self.audio_detail.clip_view_open = requested >= COLLAPSE_HEIGHT.min(minimum / 2.0);
        if !self.audio_detail.clip_view_open {
            self.audio_detail.detail_resize.preferred = resize.preferred;
        } else {
            // Keep the piano useful even with an expanded velocity lane. The
            // shared workspace budget caps the viewport in smaller windows.
            self.audio_detail.detail_resize.preferred = Some(
                self.project_spectrum_detail_height(
                    window,
                    requested.max(minimum),
                    self.project_spectrum_chrome(window, cx),
                )
                .max(minimum),
            );
        }
        cx.notify();
        true
    }
    fn detail_gesture(&self) -> Option<SplitterGesture> {
        self.audio_detail
            .detail_resize
            .resize
            .as_ref()
            .map(|r| r.gesture)
    }
    pub(super) fn clip_detail_splitter_input(&self, cx: &Context<Self>) -> SplitterInput<Self> {
        SplitterInput::new(
            cx.entity(),
            Self::detail_gesture,
            Self::clip_detail_splitter_event,
        )
    }
    pub(super) fn inspector_splitter_input(&self, cx: &Context<Self>) -> SplitterInput<Self> {
        SplitterInput::new(
            cx.entity(),
            Self::detail_gesture,
            Self::inspector_splitter_event,
        )
    }
    fn inspector_splitter_event(
        &mut self,
        event: SplitterEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let SplitterEvent::Begin(gesture) = event else {
            return self.clip_detail_splitter_event(event, window, cx);
        };
        let Some((_, id, ..)) = self.detail_audio_clip_data() else {
            return false;
        };
        let grouped = self
            .state
            .as_ref()
            .and_then(|state| state.project.clip(id))
            .and_then(|clip| clip.audio_edit())
            .and_then(|edit| edit.domain.events.as_ref())
            .is_some_and(|events| !events.sources.is_empty());
        let state = &self.audio_detail.detail_resize;
        self.begin_detail_resize(
            Resize {
                gesture,
                target: Target::Inspector(id),
                initial: state.inspector_width(self.workspace_body_width(window), grouped),
                preferred: state.inspector_width,
                generation: self.project_generation,
            },
            window,
            cx,
        )
    }
    fn begin_detail_resize(
        &mut self,
        resize: Resize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        self.cancel_midi_note_gesture();
        self.audio_detail.event.gesture = None;
        self.cancel_project_spectrum_resize(cx);
        self.cancel_console_mixer_resize(cx);
        window.focus(&self.focus);
        self.audio_detail.detail_resize.resize = Some(resize);
        cx.notify();
        true
    }
    pub(super) fn clip_detail_splitter_event(
        &mut self,
        event: SplitterEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        match event {
            SplitterEvent::Begin(gesture) => self.begin_detail_resize(
                Resize {
                    gesture,
                    target: Target::Height,
                    initial: self.audio_detail.detail_body_height,
                    preferred: self.audio_detail.detail_resize.preferred,
                    generation: self.project_generation,
                },
                window,
                cx,
            ),
            SplitterEvent::Change(delta) | SplitterEvent::Commit(delta) => {
                if self.audio_detail.detail_resize.resize.is_none() {
                    return false;
                }
                self.resize_clip_detail(delta, window, cx);
                if matches!(event, SplitterEvent::Commit(_)) {
                    self.audio_detail.detail_resize.resize = None;
                    cx.notify();
                }
                true
            }
            SplitterEvent::Cancel(_) => self.cancel_clip_detail_resize(cx),
        }
    }
    pub(super) fn clip_detail_pointer_events(
        &self,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        self.clip_detail_splitter_input(cx).pointer_layer()
    }
}
