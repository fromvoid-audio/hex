//! Event fades reuse the Arrangement handle shape and scalar edit geometry.
//! Only this editor's ordinary gesture/receipt owns previews; pointer capture
//! never prepares PCM or edits the canonical source until the one release.
use super::*;
use crate::{
    editor::fade_handles::{self, Handle},
    theme,
};
use gpui::{
    Context, IntoElement, MouseButton, PathBuilder, Point, Window, canvas, div, point, prelude::*,
    px, rgb, rgba,
};
use hex_project::{AudioEventFade, ClipFade, TempoMap};
use std::ops::Range;

pub(super) const CONTENT_TOP: f32 = 16.0;

#[derive(Clone, Copy)]
pub(super) struct FadeGesture {
    pub(super) event: AudioEvent,
    pub(super) handle: Handle,
    original: ClipFade,
    source_frame_start: u64,
    precision: fade_handles::FadeDragPrecision,
    vertical_unlocked: bool,
    vertical_dy: f64,
    // Source-frame displacement between the authored knot and its shown handle.
    source_adjustment: i128,
    origin_y: f32,
    pub(super) last_y: f32,
}
impl FadeGesture {
    pub(super) fn pointer_cursor(self) -> gpui::CursorStyle {
        gpui::CursorStyle::Arrow
    }
    pub(super) fn identity(self) -> (u64, Handle) {
        (self.event.id, self.handle)
    }
}
fn source_window(root: &AudioClipEdit, event: AudioEvent, tempo: &TempoMap) -> Option<(u64, u64)> {
    let start = root
        .event_source_frame_at(event.source, event.source_start, tempo)
        .ok()?;
    let end = root
        .event_source_frame_at(
            event.source,
            event.source_start.checked_add(event.length())?,
            tempo,
        )
        .ok()?;
    (start < end).then_some((start, end))
}
// Cropping retains the authored envelope domain. F only exposes controls; it
// must not implicitly reanchor the envelope or use a different drag baseline.
fn projected_fade(
    root: &AudioClipEdit,
    event: AudioEvent,
    tempo: &TempoMap,
) -> Option<AudioEventFade> {
    if let Some(fade) = event.fade {
        fade.reproject(|at| root.event_source_frame_at(event.source, at, tempo))
            .ok()
    } else {
        let (start, end) = source_window(root, event, tempo)?;
        AudioEventFade::new(start, ClipFade::neutral(end - start).ok()?).ok()
    }
}
// Frame projection is lossy for fractional beats. Editing one endpoint must
// not quantize the other authored knots (or a bend-only edit quantize all four).
fn retain_unchanged_knots(
    original: ClipFade,
    projected: ClipFade,
    edited: ClipFade,
    canonical: ClipFade,
) -> Option<ClipFade> {
    let knots = |shape: ClipFade| {
        [
            shape.in_start(),
            shape.in_start() + shape.fade_in(),
            shape.span() - shape.out_end_offset() - shape.fade_out(),
            shape.span() - shape.out_end_offset(),
        ]
    };
    let mut result = knots(canonical);
    for ((result, original), (before, after)) in result
        .iter_mut()
        .zip(knots(original))
        .zip(knots(projected).into_iter().zip(knots(edited)))
    {
        if before == after {
            *result = original;
        }
    }
    let [in_start, in_end, out_start, out_end] = result;
    ClipFade::new(
        canonical.span(),
        0,
        in_end.checked_sub(in_start)?,
        out_end.checked_sub(out_start)?,
    )
    .ok()?
    .with_shape(
        in_start,
        canonical.span().checked_sub(out_end)?,
        edited.in_curve(),
        edited.out_curve(),
    )
    .ok()?
    .with_curve_positions(edited.in_position(), edited.out_position())
    .ok()?
    .with_endpoint_floors(edited.in_floor(), edited.out_floor())
    .ok()
    .map(|fade| fade.with_curve_laws(edited.curve_laws()))
}
fn destination_frame(
    root: &AudioClipEdit,
    event: AudioEvent,
    tempo: &TempoMap,
    source_frame: u64,
    subframe: f64,
) -> Option<u64> {
    let raw = root
        .event_source_position_at(event.source, source_frame, tempo)
        .ok()?;
    let mut relative = i128::from(raw) - i128::from(event.source_start);
    if subframe > 0.0 {
        let next = root
            .event_source_position_at(event.source, source_frame.checked_add(1)?, tempo)
            .ok()?;
        relative =
            relative.checked_add(((next.checked_sub(raw)?) as f64 * subframe).round() as i128)?;
    }
    let at = u64::try_from(i128::from(event.start).checked_add(relative)?).ok()?;
    root.root_frame_at(at, tempo).ok()
}
// Continuous drawing/gesture coordinates, including virtual positions outside
// the root. Only the final bounded ClipFade geometry is sent to the model. This
// keeps curve motion sub-sample precise and permits a one-sample fade-out whose
// two endpoint samples coincide. The canonical frame/beat queries remain the
// authority inside each sample interval; no PCM mapping is changed here.
fn clock_coordinate(root: &AudioClipEdit, frame: f64, tempo: &TempoMap) -> Option<f64> {
    if !frame.is_finite() {
        return None;
    }
    if matches!(root.domain.clock, hex_project::AudioDomainClock::Frames(_)) {
        return Some(frame);
    }
    let total = root.root_frame_at(root.domain.clock.length(), tempo).ok()?;
    if total == 0 {
        return None;
    }
    let at = |sample: u64| -> Option<u64> {
        if sample == 0 {
            Some(0)
        } else if sample == total {
            Some(root.domain.clock.length())
        } else {
            root.root_position_at(sample, tempo).ok()
        }
    };
    if frame <= 0.0 {
        return Some(frame * at(1)? as f64).filter(|value| value.is_finite());
    }
    if frame >= total as f64 {
        let step = root.domain.clock.length().checked_sub(at(total - 1)?)?;
        return (step > 0)
            .then_some(root.domain.clock.length() as f64 + (frame - total as f64) * step as f64)
            .filter(|value| value.is_finite());
    }
    let low = (frame.floor() as u64).min(total - 1);
    let first = at(low)?;
    Some(first as f64 + at(low + 1)?.checked_sub(first)? as f64 * (frame - low as f64))
}
fn frame_coordinate(root: &AudioClipEdit, raw: f64, tempo: &TempoMap) -> Option<f64> {
    if !raw.is_finite() {
        return None;
    }
    if matches!(root.domain.clock, hex_project::AudioDomainClock::Frames(_)) {
        return Some(raw);
    }
    let total = root.root_frame_at(root.domain.clock.length(), tempo).ok()?;
    if total == 0 {
        return None;
    }
    let at = |sample: u64| -> Option<u64> {
        if sample == 0 {
            Some(0)
        } else if sample == total {
            Some(root.domain.clock.length())
        } else {
            root.root_position_at(sample, tempo).ok()
        }
    };
    if raw <= 0.0 {
        let step = at(1)?;
        return (step > 0).then_some(raw / step as f64);
    }
    if raw >= root.domain.clock.length() as f64 {
        let step = root.domain.clock.length().checked_sub(at(total - 1)?)?;
        return (step > 0)
            .then_some(total as f64 + (raw - root.domain.clock.length() as f64) / step as f64);
    }
    let guess = root
        .root_frame_at(raw.round() as u64, tempo)
        .ok()?
        .min(total);
    let low = if at(guess)? as f64 > raw {
        guess.saturating_sub(1)
    } else {
        guess.min(total - 1)
    };
    let first = at(low)?;
    let step = at(low + 1)?.checked_sub(first)?;
    (step > 0).then_some(low as f64 + (raw - first as f64) / step as f64)
}
pub(super) fn event_fade_samples(
    root: &AudioClipEdit,
    event: AudioEvent,
    projected: AudioEventFade,
    visible: Range<u64>,
    tempo: &TempoMap,
) -> Vec<(f32, f32)> {
    let shape = projected.shape();
    if visible.start >= visible.end || shape.is_neutral() {
        return Vec::new();
    }
    let length = visible.end - visible.start;
    let base_count = length.min(32) as usize;
    let mut frames = Vec::with_capacity(base_count + 256);
    for index in 0..base_count {
        let frame = visible.start
            + crate::editor::waveform::fraction_u64(
                length.saturating_sub(1),
                index,
                base_count.saturating_sub(1),
            );
        frames.push(frame);
    }
    frames.push(visible.start);
    frames.push(visible.end - 1);
    let origin = projected.source_start();
    for pos in crate::editor::waveform::fade_domain_positions(shape) {
        let Some(source_frame) = origin.checked_add(pos) else {
            continue;
        };
        let Some(frame) = destination_frame(root, event, tempo, source_frame, 0.0) else {
            continue;
        };
        for candidate in [frame.saturating_sub(1), frame, frame.saturating_add(1)] {
            if visible.contains(&candidate) {
                frames.push(candidate);
            }
        }
    }
    frames.sort_unstable();
    frames.dedup();
    let denom = length.saturating_sub(1).max(1) as f32;
    frames
        .into_iter()
        .map(|frame| {
            let x = (frame - visible.start) as f32 / denom;
            let gain = root
                .root_position_at(frame, tempo)
                .ok()
                .and_then(|at| {
                    event
                        .source_start
                        .checked_add(at.saturating_sub(event.start))
                })
                .and_then(|at| root.event_source_frame_at(event.source, at, tempo).ok())
                .map_or(1.0, |at| {
                    at.checked_sub(origin).map_or(0.0, |p| shape.gain_at(p))
                });
            (x, gain)
        })
        .collect()
}

impl EditorView {
    pub(in crate::editor) fn event_fade_key_down(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if event.keystroke.key == "escape"
            && self
                .audio_detail
                .event
                .gesture
                .as_ref()
                .is_some_and(|g| matches!(g.kind, Kind::Fade(_)))
        {
            self.audio_detail.event.gesture = None;
            self.audio_detail.event.fade_handle_hover = None;
            let owner = cx.entity_id();
            let entity = cx.entity().downgrade();
            window.defer(cx, move |window, cx| {
                if entity
                    .read_with(cx, |view, _| view.audio_detail.event.gesture.is_none())
                    .unwrap_or(true)
                {
                    window.cancel_pointer_capture_for(owner, cx);
                }
            });
            cx.notify();
            cx.stop_propagation();
            return true;
        }
        if event.keystroke.key != "f"
            || event.keystroke.modifiers.modified()
            || self.mode != crate::editor::EditorMode::Arrangement
            || !self.audio_detail.focus.is_focused(window)
            || self.recording.computer_keyboard.enabled
            || self.settings.theme.open
            || self.interaction.context_menu.is_some()
            || self.gain_numeric_editing(cx)
            || self.persistence.opening_project
            || self.persistence.close_prompt_open
            || self.persistence.save_dialog_open
            || self.persistence.export_dialog_open
        {
            return false;
        }
        if !event.is_held && !self.audio_detail.event.fade_key_held {
            self.audio_detail.event.fade_key_held = true;
            cx.notify();
        }
        cx.stop_propagation();
        true
    }
    fn fade_pointer_source_frame(
        &self,
        root: &AudioClipEdit,
        event: AudioEvent,
        x: f32,
    ) -> Option<f64> {
        let bounds = self.audio_detail.event.bounds?;
        let width = f64::from(f32::from(bounds.size.width));
        if !x.is_finite() || !width.is_finite() || width <= 0.0 {
            return None;
        }
        let local = self.event_root_window(root)?;
        let tempo = self.state.as_ref()?.project.tempo_map();
        let frame = local.start as f64
            + (f64::from(x) - f64::from(f32::from(bounds.left()))) / width * local.length as f64;
        let raw = clock_coordinate(root, frame, tempo)?
            + (i128::from(event.source_start) - i128::from(event.start)) as f64;
        frame_coordinate(root, raw, tempo).filter(|frame| frame.is_finite())
    }
    pub(super) fn event_update_fade_pointer(
        &mut self,
        x: f32,
        y: f32,
        platform: bool,
        fine: bool,
        unlock_vertical: bool,
    ) -> bool {
        if !x.is_finite() || !y.is_finite() || !self.event_context_current() || self.edit_pending()
        {
            self.audio_detail.event.fade_handle_hover = None;
            return self.audio_detail.event.gesture.take().is_some();
        }
        let Some(mut gesture) = self.audio_detail.event.gesture.clone() else {
            return false;
        };
        let Kind::Fade(mut fade) = gesture.kind else {
            return false;
        };
        let Some((_, root, _)) = self.event_context() else {
            return false;
        };
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        let clip_active = self
            .detail_clip_id()
            .and_then(|id| {
                state
                    .project
                    .clip(id)
                    .map(|clip| self.displayed_clip_active(id, clip.active()))
            })
            .unwrap_or(true);
        if !clip_active {
            self.audio_detail.event.gesture = None;
            self.audio_detail.event.fade_handle_hover = None;
            return true;
        }
        let Some(pointer) = self.fade_pointer_source_frame(&root, fade.event, x) else {
            self.audio_detail.event.gesture = None;
            self.audio_detail.event.fade_handle_hover = None;
            return true;
        };
        let prev_dy = fade.precision.delta().1;
        let Some((delta, dy)) = fade.precision.update(pointer, f64::from(y), fine) else {
            self.audio_detail.event.gesture = None;
            self.audio_detail.event.fade_handle_hover = None;
            return true;
        };
        let step_dy = dy - prev_dy;
        let raw_dy = y - fade.origin_y;
        let height = self
            .audio_detail
            .event
            .bounds
            .map_or(8.0, |b| (f32::from(b.size.height) - 44.0).max(8.0));
        let bend = (dy * 2002.0 / f64::from(height))
            .round()
            .clamp(-2000.0, 2000.0) as i16;
        let before_moved = gesture.moved;
        let before_operation = gesture.operation.clone();
        gesture.pointer_x = x;
        fade.last_y = y;
        gesture.moved |= (x - gesture.origin_x).abs() >= 1.0 || raw_dy.abs() >= 1.0;
        let is_bottom = matches!(fade.handle, Handle::InBottom | Handle::OutBottom);
        let vertical_floor_mode = is_bottom && (unlock_vertical || fade.vertical_unlocked);
        gesture.operation = if is_bottom && !vertical_floor_mode {
            if delta.round() == 0.0 {
                None
            } else {
                let relative = if fade.handle == Handle::InBottom {
                    fade.original.in_start()
                } else {
                    fade.original.span() - fade.original.out_end_offset()
                };
                let Some(last_frame) = root
                    .event_source_clock(fade.event.source)
                    .and_then(|clock| {
                        root.event_source_frame_at(
                            fade.event.source,
                            clock.length(),
                            state.project.tempo_map(),
                        )
                    })
                    .ok()
                else {
                    return false;
                };
                let frame = (i128::from(fade.source_frame_start) + i128::from(relative))
                    .saturating_add(fade.source_adjustment)
                    .saturating_add(delta.round() as i128)
                    .clamp(0, i128::from(last_frame)) as u64;
                let Some(raw) = root
                    .event_source_position_at(fade.event.source, frame, state.project.tempo_map())
                    .ok()
                else {
                    return false;
                };
                let at = (i128::from(fade.event.start) + i128::from(raw)
                    - i128::from(fade.event.source_start))
                .clamp(
                    i128::from(editor_bounds(&root).0),
                    i128::from(editor_bounds(&root).1),
                ) as u64;
                let at = if platform {
                    self.event_snap_position(at, self.audio_detail.event.grid == SnapGrid::Off)
                        .unwrap_or(at)
                } else {
                    at
                };
                let (start, end) = if fade.handle == Handle::InBottom {
                    (at.min(fade.event.end - 1), fade.event.end)
                } else {
                    (fade.event.start, at.max(fade.event.start + 1))
                };
                (start != fade.event.start || end != fade.event.end).then_some(
                    AudioEventEdit::Trim {
                        event: fade.event.id,
                        start,
                        end,
                    },
                )
            }
        } else {
            let next = if vertical_floor_mode {
                fade.vertical_unlocked = true;
                if unlock_vertical && step_dy.is_finite() {
                    fade.vertical_dy += step_dy;
                }
                let floor_delta = (-fade.vertical_dy * 1000.0 / f64::from(height))
                    .round()
                    .clamp(-1000.0, 1000.0) as i16;
                fade_handles::edited_bottom_floor(fade.original, fade.handle, floor_delta)
            } else {
                let delta = if delta.round() != 0.0 {
                    delta + fade.source_adjustment as f64
                } else {
                    delta
                };
                fade_handles::edited_fade(fade.original, fade.handle, delta, bend)
            };
            next.filter(|next| *next != fade.original).and_then(|next| {
                let tempo = state.project.tempo_map();
                let (first, end) = if let Some(original) = fade.event.fade {
                    (
                        original.source_start(),
                        original
                            .source_start()
                            .checked_add(original.shape().span())?,
                    )
                } else {
                    (
                        fade.event.source_start,
                        fade.event.source_start.checked_add(fade.event.length())?,
                    )
                };
                let frame_end = fade.source_frame_start.checked_add(next.span())?;
                let canonical = AudioEventFade::new(fade.source_frame_start, next)
                    .ok()?
                    .reproject(|at| {
                        if at == fade.source_frame_start {
                            Ok(first)
                        } else if at == frame_end {
                            Ok(end)
                        } else {
                            root.event_source_position_at(fade.event.source, at, tempo)
                                .map(|p| p.clamp(first, end))
                        }
                    })
                    .ok()?;
                let canonical = if let Some(original) = fade.event.fade {
                    AudioEventFade::new(
                        canonical.source_start(),
                        retain_unchanged_knots(
                            original.shape(),
                            fade.original,
                            next,
                            canonical.shape(),
                        )?,
                    )
                    .ok()?
                } else {
                    canonical
                };
                Some(AudioEventEdit::SetFade {
                    event: fade.event.id,
                    fade: (!canonical.shape().is_neutral()).then_some(canonical),
                })
            })
        };
        let changed = gesture.moved != before_moved || gesture.operation != before_operation;
        gesture.kind = Kind::Fade(fade);
        self.audio_detail.event.gesture = Some(gesture);
        changed
    }
    pub(in crate::editor) fn update_audio_event_fade_pointer(
        &mut self,
        position: Point<gpui::Pixels>,
        platform: bool,
        fine: bool,
        unlock_vertical: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self
            .audio_detail
            .event
            .gesture
            .as_ref()
            .is_some_and(|g| matches!(g.kind, Kind::Fade(_)))
        {
            return false;
        }
        // Focus effects are delivered after paint. Refuse a release against the
        // current focus immediately, even before the deferred blur listener.
        if !self.audio_detail.focus.is_focused(window) {
            self.audio_detail.event.gesture = None;
            self.audio_detail.event.fade_handle_hover = None;
            self.audio_detail.event.fade_key_held = false;
            cx.notify();
            return true;
        }
        if self.event_update_fade_pointer(
            f32::from(position.x),
            f32::from(position.y),
            platform,
            fine,
            unlock_vertical,
        ) {
            cx.notify();
        }
        true
    }
    pub(in crate::editor) fn finish_audio_event_fade_pointer(
        &mut self,
        position: Point<gpui::Pixels>,
        platform: bool,
        fine: bool,
        unlock_vertical: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.update_audio_event_fade_pointer(
            position,
            platform,
            fine,
            unlock_vertical,
            window,
            cx,
        ) {
            return false;
        }
        if let Some(operation) = self
            .audio_detail
            .event
            .gesture
            .as_ref()
            .filter(|gesture| gesture.moved)
            .and_then(|gesture| gesture.operation.clone())
        {
            self.event_commit(operation);
        }
        self.audio_detail.event.gesture = None;
        cx.notify();
        true
    }
    pub(super) fn event_fade_elements(
        &self,
        root: &AudioClipEdit,
        event: AudioEvent,
        event_frames: Range<u64>,
        visible: Range<u64>,
        viewport_length: u64,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        let Some(state) = self.state.as_ref() else {
            return Vec::new();
        };
        let clip_active = self
            .detail_clip_id()
            .and_then(|id| {
                state
                    .project
                    .clip(id)
                    .map(|clip| self.displayed_clip_active(id, clip.active()))
            })
            .unwrap_or(true);
        let held = clip_active && self.audio_detail.event.fade_key_held;
        let captured = clip_active
            .then(|| {
                self.audio_detail
                    .event
                    .gesture
                    .as_ref()
                    .and_then(|g| match g.kind {
                        Kind::Fade(f) => Some(f.identity()),
                        _ => None,
                    })
                    .or_else(|| {
                        self.audio_detail
                            .event
                            .pending
                            .as_ref()
                            .filter(|p| Some(p.owner) == self.audio_detail.event.owner)
                            .and_then(|p| p.fade_handle)
                    })
            })
            .flatten();
        let active = captured.is_some_and(|(id, _)| id == event.id);
        let hovered = clip_active
            && (self.audio_detail.event.fade_hover == Some(event.id)
                || self
                    .audio_detail
                    .event
                    .fade_handle_hover
                    .is_some_and(|(id, _)| id == event.id));
        if !held && !active && !hovered && event.fade.is_none_or(|fade| fade.shape().is_neutral()) {
            return Vec::new();
        }
        let Some(geometry) = projected_fade(root, event, state.project.tempo_map()) else {
            return Vec::new();
        };
        let visible_start = visible.start;
        let visible_end = visible.end;
        let width = self.audio_detail.event.bounds.map_or(96.0, |bounds| {
            f32::from(bounds.size.width) * (visible_end - visible_start) as f32
                / viewport_length.max(1) as f32
        });
        let projected = event
            .fade
            .filter(|fade| !fade.shape().is_neutral())
            .map(|_| geometry);
        let controls = geometry.shape();
        let origin = geometry.source_start();
        let event_id = event.id;
        let mut elements = Vec::new();
        // Shade uses adaptive gain-spaced breakpoints inside each fade ramp so
        // short curved fades on long events stay smooth without painting a
        // full-width line across neutral fade-free events.
        if let Some(projected) = projected {
            let samples = event_fade_samples(
                root,
                event,
                projected,
                visible.clone(),
                state.project.tempo_map(),
            );
            if samples.len() >= 2 {
                let stroke_width = if active || hovered || held { 1.25 } else { 1.0 };
                elements.push(
                    div()
                        .debug_selector(move || format!("audio-event-fade-shade-{event_id}"))
                        .child(
                            canvas(
                                |_, _, _| (),
                                move |b, _, window, cx| {
                                    let mut path = PathBuilder::stroke(px(stroke_width));
                                    let mut shade = PathBuilder::fill();
                                    if let Some(&(first_x, _)) = samples.first() {
                                        shade.move_to(point(
                                            b.left() + b.size.width * first_x,
                                            b.top(),
                                        ));
                                    }
                                    for (index, &(x, gain)) in samples.iter().enumerate() {
                                        let p = point(
                                            b.left() + b.size.width * x,
                                            b.top() + b.size.height * (1.0 - gain),
                                        );
                                        shade.line_to(p);
                                        if index == 0 {
                                            path.move_to(p);
                                        } else {
                                            path.line_to(p);
                                        }
                                    }
                                    if let Some(&(last_x, _)) = samples.last() {
                                        shade.line_to(point(
                                            b.left() + b.size.width * last_x,
                                            b.top(),
                                        ));
                                    }
                                    shade.close();
                                    if let Ok(shade) = shade.build() {
                                        window.paint_path(shade, rgba(theme::CLIP_FADE_SHADE));
                                    }
                                    if let Ok(path) = path.build() {
                                        window.paint_path(
                                            path,
                                            rgb(theme::color_in(cx, theme::PaletteRole::Primary)),
                                        );
                                    }
                                },
                            )
                            .absolute()
                            .inset_0(),
                        )
                        .absolute()
                        .top(px(CONTENT_TOP))
                        .bottom_0()
                        .left_0()
                        .right_0()
                        .into_any_element(),
                );
            }
        }
        if !clip_active {
            return elements;
        }
        let Some(bounds) = self.audio_detail.event.bounds else {
            return elements;
        };
        let height = f32::from(bounds.size.height) - 28.0;
        if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 16.0 {
            return elements;
        }
        let Some((source_start, source_end)) =
            source_window(root, event, state.project.tempo_map())
        else {
            return elements;
        };
        // The event has a one-pixel border. Fit hit boxes to its inner width,
        // even when a short event is zoomed out.
        let inner_width = (width - 2.0).max(0.0);
        let size = inner_width.min(8.0);
        if size == 0.0 {
            return elements;
        }
        let inset = size / 2.0;
        let tempo = state.project.tempo_map();
        let placed = fade_handles::knots(controls).map(|(handle, (position, subframe), gain)| {
            let source = origin.checked_add(position)?;
            let (displayed_source, frame) = match handle {
                Handle::InBottom => (source_start, event_frames.start),
                Handle::OutBottom => (source_end - 1, event_frames.end - 1),
                Handle::InTop if controls.fade_in() == 0 || source < source_start => {
                    (source_start, event_frames.start)
                }
                Handle::OutTop if controls.fade_out() == 0 || source >= source_end => {
                    (source_end - 1, event_frames.end - 1)
                }
                Handle::InTop if source >= source_end => (source_end - 1, event_frames.end - 1),
                Handle::OutTop if source < source_start => (source_start, event_frames.start),
                _ => {
                    if source < source_start
                        || source >= source_end
                        || matches!(handle, Handle::InCurve) && controls.fade_in() < 3
                        || matches!(handle, Handle::OutCurve) && controls.fade_out() < 3
                    {
                        return None;
                    }
                    let frame = destination_frame(root, event, tempo, source, subframe)?;
                    (
                        source,
                        frame.clamp(event_frames.start, event_frames.end - 1),
                    )
                }
            };
            if !visible.contains(&frame) {
                return None;
            }
            let knot_x = ((frame - visible_start) as f32
                / (visible_end - visible_start).saturating_sub(1).max(1) as f32)
                * inner_width;
            let x = knot_x.clamp(inset, inner_width - inset);
            let adjustment = i128::from(displayed_source) - i128::from(source);
            Some((handle, x, knot_x - x, gain, adjustment))
        });
        let [in_top, _, _, out_top, _, _] = placed;
        let top_overlap = in_top
            .zip(out_top)
            .is_some_and(|((_, in_x, ..), (_, out_x, ..))| (in_x - out_x).abs() < size);
        let narrow = width < 16.0 || controls.span() == 1;
        for (handle, x, knot_offset_x, gain, source_adjustment) in placed.into_iter().flatten() {
            let bottom_body_height = (height - CONTENT_TOP - 2.0).max(8.0);
            let bottom_knot_y = CONTENT_TOP + bottom_body_height * (1.0 - gain.clamp(0.0, 1.0));
            let bottom_min_y = (CONTENT_TOP + inset).min(height - inset - 2.0);
            let bottom_max_y = height - inset - 2.0;
            let (y, knot_offset_y) = match handle {
                Handle::InTop => (20.0, -4.0),
                Handle::OutTop if top_overlap => (28.0, -4.0),
                Handle::OutTop => (20.0, -4.0),
                Handle::InBottom if gain > 0.0 => {
                    let target = bottom_knot_y.clamp(bottom_min_y, bottom_max_y);
                    (target, bottom_knot_y - target)
                }
                Handle::OutBottom if gain > 0.0 => {
                    let target = bottom_knot_y.clamp(bottom_min_y, bottom_max_y);
                    (target, bottom_knot_y - target)
                }
                Handle::InBottom => (bottom_max_y, 4.0),
                Handle::OutBottom if narrow => (height - inset - 10.0, 4.0),
                Handle::OutBottom => (bottom_max_y, 4.0),
                _ => (16.0 + (height - 16.0) * (1.0 - gain).clamp(0.1, 0.9), 0.0),
            };
            let y = y.clamp(inset, height - inset - 2.0);
            let selector = format!("audio-event-{}-{}", handle.name(), event.id);
            let paint_state = if captured == Some((event.id, handle)) {
                theme::FadeHandleState::Active
            } else if captured.is_none()
                && self.audio_detail.event.fade_handle_hover == Some((event.id, handle))
            {
                theme::FadeHandleState::Hover
            } else {
                theme::FadeHandleState::Idle
            };
            let owner = self.audio_detail.event.owner;
            let revision = self.audio_detail.event.revision;
            elements.push(
                div()
                    .id((handle.name(), event.id))
                    .debug_selector(move || selector.clone())
                    .absolute()
                    .left(px(x - inset))
                    .top(px(y - inset))
                    .w(px(size))
                    .h(px(size))
                    .children([fade_handles::handle_shape(
                        handle,
                        knot_offset_x,
                        knot_offset_y,
                        paint_state,
                    )])
                    .cursor(gpui::CursorStyle::Arrow)
                    .on_hover(cx.listener(move |view, hovered: &bool, _, cx| {
                        let state = &mut view.audio_detail.event;
                        if state.owner != owner || state.revision != revision {
                            return;
                        }
                        if *hovered && state.gesture.is_some() {
                            return;
                        }
                        let target = (event.id, handle);
                        let next = if *hovered {
                            Some(target)
                        } else {
                            state.fade_handle_hover.filter(|current| *current != target)
                        };
                        if next != state.fade_handle_hover {
                            state.fade_handle_hover = next;
                            cx.notify();
                        }
                    }))
                    .tooltip(move |_, cx| {
                        let reset_hint = match handle {
                            Handle::InCurve if controls.ramp_is_curved(false) => {
                                " · double click to straighten"
                            }
                            Handle::OutCurve if controls.ramp_is_curved(true) => {
                                " · double click to straighten"
                            }
                            Handle::InTop if controls.fade_in() > 0 || controls.in_floor() > 0 => {
                                " · double click to reset"
                            }
                            Handle::OutTop
                                if controls.fade_out() > 0 || controls.out_floor() > 0 =>
                            {
                                " · double click to reset"
                            }
                            Handle::InBottom if controls.in_floor() > 0 => {
                                " · opt-drag for vertical · double click to reset"
                            }
                            Handle::OutBottom if controls.out_floor() > 0 => {
                                " · opt-drag for vertical · double click to reset"
                            }
                            Handle::InBottom | Handle::OutBottom => " · opt-drag for vertical",
                            _ => "",
                        };
                        cx.new(|_| crate::editor::waveform::ClipTooltip {
                            kind: crate::tooltips::Kind::control(handle.name().replace('-', " ")),
                            name: format!(
                                "{}{} · shift for fine",
                                handle.name().replace('-', " "),
                                reset_hint,
                            ),
                        })
                        .into()
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |v, e: &gpui::MouseDownEvent, window, cx| {
                            if !v.edit_pending()
                                && v.event_context_current()
                                && v.audio_detail.event.gesture.is_none()
                                && f32::from(e.position.x).is_finite()
                                && f32::from(e.position.y).is_finite()
                            {
                                v.audio_detail.focus.focus(window);
                                v.advance_selection_intent();
                                v.audio_detail.event.selected = Some(event.id);
                                v.audio_detail.event.range = None;
                                if e.click_count >= 2 {
                                    if let Some(fade) = event.fade
                                        && let Some(next_shape) =
                                            fade_handles::double_click_fade(fade.shape(), handle)
                                    {
                                        let next_fade = (!next_shape.is_neutral())
                                            .then(|| {
                                                AudioEventFade::new(fade.source_start(), next_shape)
                                                    .ok()
                                            })
                                            .flatten();
                                        v.audio_detail.event.fade_hover = None;
                                        v.audio_detail.event.fade_handle_hover = None;
                                        v.event_commit(AudioEventEdit::SetFade {
                                            event: event.id,
                                            fade: next_fade,
                                        });
                                    }
                                } else if let Some((_, root, _)) = v.event_context()
                                    && let Some(anchor) = v.fade_pointer_source_frame(
                                        &root,
                                        event,
                                        f32::from(e.position.x),
                                    )
                                {
                                    let fade = FadeGesture {
                                        event,
                                        handle,
                                        original: controls,
                                        source_frame_start: origin,
                                        precision: fade_handles::FadeDragPrecision::new(
                                            anchor,
                                            f64::from(f32::from(e.position.y)),
                                        ),
                                        vertical_unlocked: e.modifiers.alt
                                            && matches!(
                                                handle,
                                                Handle::InBottom | Handle::OutBottom
                                            ),
                                        vertical_dy: 0.0,
                                        source_adjustment,
                                        origin_y: f32::from(e.position.y),
                                        last_y: f32::from(e.position.y),
                                    };
                                    if !v.capture_audio_event_pointer(Kind::Fade(fade), window, cx)
                                    {
                                        return;
                                    }
                                    v.audio_detail.event.fade_hover = None;
                                    v.audio_detail.event.fade_handle_hover = None;
                                    v.audio_detail.event.gesture = Some(Gesture {
                                        anchor: 0,
                                        pointer_x: f32::from(e.position.x),
                                        origin_x: f32::from(e.position.x),
                                        moved: false,
                                        kind: Kind::Fade(fade),
                                        placement: None,
                                        operation: None,
                                    });
                                }
                                cx.notify();
                            }
                            cx.stop_propagation();
                        }),
                    )
                    .on_click(|_, _, cx| cx.stop_propagation())
                    .into_any_element(),
            );
        }
        elements
    }
}
