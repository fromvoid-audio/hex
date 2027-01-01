//! Audio event editor view assembly and shared frame geometry.

mod events;
pub(super) mod gestures;
mod markers_layer;
mod overlays;
mod sample_drop;
mod toolbar;

use super::*;
use crate::editor::clip_gain::{
    STRIP_HEIGHT as EVENT_GAIN_STRIP_HEIGHT, STRIP_INSET as EVENT_GAIN_INNER_INSET,
    STRIP_MIN_WIDTH as EVENT_GAIN_MIN_WIDTH,
};
use crate::theme;
use gpui::{Context, Div, MouseButton, div, prelude::*, rgb};
use std::borrow::Cow;

const EVENT_RULER_HEIGHT: f32 = crate::editor::timeline_strip::RULER_HEIGHT;
const EVENT_TOP: f32 = EVENT_RULER_HEIGHT + 1.0;
const EVENT_HEADER_HEIGHT: f32 = crate::editor::clip_name::CLIP_NAME_HEIGHT;
// GPUI includes the bottom of a hitbox. Stop at the header's last pixel so
// the first row of the waveform already shows the time-selection cursor.
const EVENT_HEADER_LAST_ROW: f32 = EVENT_HEADER_HEIGHT - 1.0;
const EVENT_BORDER_WIDTH: f32 = 1.0;
// Include the border around the caption, then yield to the fade handles.
const EVENT_TRIM_BOTTOM: f32 = fades::CONTENT_TOP + EVENT_BORDER_WIDTH;
const EVENT_GAIN_OUTER_INSET: f32 = EVENT_BORDER_WIDTH + EVENT_GAIN_INNER_INSET;

/// Single geometric source of truth shared by the painted top-edge gain strip
/// and pointer hit-testing. Covers the 1 px top event border plus the 4 px
/// inner gain strip between trim corners when the event is wide enough.
pub(super) fn gain_strip_contains(local_y: f32, offset: f32, x_start: f32, x_end: f32) -> bool {
    if !local_y.is_finite() || !offset.is_finite() || !x_start.is_finite() || !x_end.is_finite() {
        return false;
    }
    let width = x_end - x_start;
    width >= EVENT_GAIN_MIN_WIDTH
        && (EVENT_TOP..EVENT_TOP + EVENT_BORDER_WIDTH + EVENT_GAIN_STRIP_HEIGHT).contains(&local_y)
        && offset >= x_start + EVENT_GAIN_OUTER_INSET
        && offset <= x_end - EVENT_GAIN_OUTER_INSET
}

struct RenderFrame<'a> {
    owner: (ClipId, u64),
    revision: u64,
    clip_id: ClipId,
    state: &'a crate::editor::ViewState,
    clip: &'a hex_project::Clip,
    gain_preview: Option<hex_project::ClipGain>,
    clip_gain: f32,
    events: &'a hex_project::AudioEvents,
    operation: Option<&'a AudioEventEdit>,
    placement: Option<&'a placement::Preview>,
    preview: &'a hex_project::AudioEvents,
    canonical_root: &'a AudioClipEdit,
    root: &'a AudioClipEdit,
    local: SignedFrameViewport,
    root_window: SignedFrameViewport,
    project_window: SignedFrameViewport,
    viewport: Viewport,
    first: u64,
    width: f32,
    track: hex_project::TrackId,
}

impl RenderFrame<'_> {
    fn frame_at(&self, position: u64) -> Option<u64> {
        self.root
            .root_frame_at(position, self.state.project.tempo_map())
            .ok()
    }

    fn frame_to_x(&self, frame: u64) -> f32 {
        self.root_window.fraction(i128::from(frame)).unwrap_or(0.0) as f32
    }

    fn display_position(&self, position: u64) -> Option<u64> {
        self.placement
            .map_or(Some(position), |p| p.position(position))
    }
}

pub(in crate::editor) fn view(
    view: &mut EditorView,
    render_window: &gpui::Window,
    cx: &mut Context<EditorView>,
    track: hex_project::TrackId,
    toolbar: gpui::Stateful<Div>,
) -> Option<gpui::Stateful<Div>> {
    let (clip_id, root, _) = view.event_context()?;
    view.sync_audio_navigation();
    let analysis_source = view.state.as_ref().and_then(|state| {
        let clip = state.project.editable_audio_clip(clip_id)?;
        transients::supports_root(&root)
            .then(|| state.waveforms.get(&clip.asset()).cloned())
            .flatten()
    });
    view.sync_audio_event_transients(analysis_source, cx);
    let owner = (clip_id, view.project_generation);
    let state = view.state.as_ref()?;
    let revision = state.revision;
    let clip = state.project.editable_audio_clip(clip_id)?.clone();
    let gain_preview = view.waveform_clip_gain(&clip);
    let clip_gain = gain_preview.unwrap_or(clip.gain()).linear();
    let events = match clip.editable_audio_events_view() {
        Ok(events) => events,
        Err(error) => {
            return Some(
                div()
                    .id("audio-event-editor-limit")
                    .flex_1()
                    .text_xs()
                    .child(theme::text(error.0)),
            );
        }
    };
    view.audio_detail
        .event
        .reconcile_objects(&events.events, content_bounds(&root));
    let pending = view
        .audio_detail
        .event
        .pending
        .as_ref()
        .filter(|p| p.owner == owner);
    let operation = pending.map(|p| &p.operation).or_else(|| {
        view.audio_detail
            .event
            .gesture
            .as_ref()
            .and_then(|g| g.operation.as_ref())
    });
    let placement = pending.and_then(|p| p.placement.as_deref()).or_else(|| {
        view.audio_detail
            .event
            .gesture
            .as_ref()
            .and_then(|g| g.placement.as_deref())
    });
    let edited = pending.map(|p| Cow::Borrowed(&p.preview)).or_else(|| {
        placement
            .map(|p| p.clip().audio_events())
            .or_else(|| {
                operation.and_then(|op| {
                    clip.preview_audio_event_edit(op.clone(), state.project.tempo_map())
                        .ok()
                })
            })
            .map(Cow::Owned)
    });
    let intersections = edited
        .as_ref()
        .and(operation)
        .map(|op| {
            placement.map_or_else(
                || paint::replacement_spans(&events, op),
                |p| p.replacement_spans(&events, op),
            )
        })
        .unwrap_or_default();
    let preview = edited.as_deref().unwrap_or(&events);
    let canonical_root = root;
    let root = placement.map_or_else(|| canonical_root.clone(), |p| p.clip().audio_event_root());
    let local = view.event_frame_window(&canonical_root);
    let root_window = view
        .event_root_window(&canonical_root)?
        .shifted(placement.map_or(0, |p| p.frame_shift()))?;
    let project_window = view.event_project_window(&canonical_root)?;
    let viewport = project_window
        .visible_unsigned()
        .unwrap_or(Viewport::fit(0));
    let first = root
        .root_frame_at(editor_bounds(&root).0, state.project.tempo_map())
        .ok()?;
    let width = view
        .audio_detail
        .event
        .bounds
        .map_or(640.0, |bounds| f32::from(bounds.size.width));
    let frame = RenderFrame {
        owner,
        revision,
        clip_id,
        state,
        clip: &clip,
        gain_preview,
        clip_gain,
        events: &events,
        operation,
        placement,
        preview,
        canonical_root: &canonical_root,
        root: &root,
        local,
        root_window,
        project_window,
        viewport,
        first,
        width,
        track,
    };

    let active_theme = theme::ActiveTheme::get(cx);
    let body = div()
        .id("audio-events-waveform")
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                let selection = &view.audio_detail.event;
                if selection.owner == Some(owner)
                    && selection.revision == revision
                    && let Some(bounds) = selection.bounds
                    && (0.0..EVENT_RULER_HEIGHT)
                        .contains(&f32::from(event.position.y - bounds.top()))
                    && let Some(position) = view.editable_audio_start_cursor()
                {
                    view.open_clip_start_menu(
                        event.position,
                        crate::editor::context_menu::ClipStart::Audio(position),
                        window,
                        cx,
                    );
                }
            }),
        )
        .on_mouse_down(
            MouseButton::Middle,
            cx.listener(|view, event: &gpui::MouseDownEvent, window, cx| {
                if view.begin_audio_pan(false, event.position, window, cx) {
                    cx.stop_propagation();
                    cx.notify();
                }
            }),
        )
        .on_scroll_wheel(cx.listener(|view, event, window, cx| {
            if view.audio_navigation_wheel(event, false, window, cx) {
                cx.stop_propagation();
                cx.notify();
            }
        }))
        .debug_selector(|| "audio-events-waveform".into())
        .relative()
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_hidden()
        .bg(rgb(active_theme.color(theme::PaletteRole::Raised)))
        .cursor(gpui::CursorStyle::Arrow);

    let (body, grid_lines) = overlays::add_grid_and_ruler(
        body,
        view,
        &frame,
        active_theme,
        render_window.scale_factor(),
    )?;
    let body = events::add_event_elements(body, view, &frame, render_window, cx)?;
    let body = markers_layer::add_markers_and_transients(body, view, &frame, cx);
    let body = overlays::add_foreground_overlays(
        body,
        view,
        &frame,
        grid_lines,
        intersections,
        render_window,
        cx,
    )?;
    let body = sample_drop::attach(body, view, &frame, cx);
    let body = gestures::attach_pointer_handlers(body, cx);
    let toolbar = toolbar.child(toolbar::event_controls(view, preview, cx));
    let body = body.children(view.time_selection_cursor_layer());

    let root = div()
        .id("audio-event-editor")
        .debug_selector(|| "audio-event-editor".into())
        .track_focus(&view.audio_detail.focus)
        .key_context("hex_audio_events")
        .min_w_0()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .child(toolbar)
        .children(view.audio_loop_ruler(render_window, cx))
        .child(body);
    Some(gestures::attach_actions(root, cx))
}

pub(super) fn original_waveform_event(
    originals: &[AudioEvent],
    index: usize,
    event: AudioEvent,
) -> Option<&AudioEvent> {
    if let Some(original) = originals
        .get(index)
        .filter(|original| original.id == event.id)
    {
        return Some(original);
    }
    originals
        .iter()
        .find(|original| original.id == event.id)
        .or_else(|| {
            originals.iter().find(|original| {
                original.source == event.source
                    && original.active == event.active
                    && original.fade == event.fade
                    && original.source_start <= event.source_start
                    && event.source_start + event.length()
                        <= original.source_start + original.length()
            })
        })
}

// The sidecar is the accepted, event-composed root (not the original asset).
// Preview pieces therefore refer back to the current event's destination there.
pub(super) fn prepared_waveform_position(
    event: AudioEvent,
    original: AudioEvent,
    visible: u64,
) -> Option<u64> {
    original
        .start
        .checked_add(event.source_start.saturating_sub(original.source_start))?
        .checked_add(visible.checked_sub(event.start)?)
}
