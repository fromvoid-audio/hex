//! Warp marker handles (direct, scoped, held) and transient ticks for audio events.

use super::super::*;
use super::{EVENT_TOP, RenderFrame};
use crate::theme;
use gpui::{Context, Div, Stateful, div, prelude::*, px, relative, rgb};

pub(super) fn add_markers_and_transients(
    mut body: Stateful<Div>,
    view: &EditorView,
    frame: &RenderFrame<'_>,
    cx: &mut Context<EditorView>,
) -> Stateful<Div> {
    let active_theme = theme::ActiveTheme::get(cx);
    let direct_warp_event = markers::displayed_direct_event(frame.root, frame.preview);
    let scoped_warp = view
        .audio_detail
        .event
        .selected
        .filter(|_| direct_warp_event.is_none())
        .and_then(|event| markers::EventWarp::new(frame.preview, frame.root, event));
    let warp = view
        .audio_detail
        .clip_controls
        .pending_warp_settings(frame.clip_id)
        .or_else(|| {
            frame
                .root
                .domain
                .warp
                .as_ref()
                .filter(|_| frame.root.domain.warp_enabled)
        });
    let held_marker = view
        .audio_detail
        .event
        .gesture
        .as_ref()
        .and_then(|gesture| {
            if let Kind::WarpMarker {
                source_frame,
                beat,
                event,
            } = gesture.kind
                && gesture.moved
            {
                Some((source_frame, beat, event))
            } else {
                None
            }
        });
    if let Some(event) = direct_warp_event
        && let Some(warp) = warp
    {
        for marker in warp
            .markers
            .iter()
            .skip(1)
            .take(warp.markers.len().saturating_sub(2))
        {
            if held_marker
                .is_some_and(|(source, _, event)| event.is_none() && source == marker.source_frame)
            {
                continue;
            }
            let position = match frame.root.domain.clock {
                hex_project::AudioDomainClock::Beats(_) => Some(marker.beat.raw()),
                hex_project::AudioDomainClock::Frames(_) => transients::event_position(
                    frame.root,
                    event,
                    marker.source_frame,
                    frame.state.project.tempo_map(),
                ),
            };
            if let Some(marker_frame) = position
                .and_then(|pos| frame.frame_at(pos))
                .filter(|marker_frame| frame.root_window.contains(i128::from(*marker_frame)))
            {
                body = body.children([markers::marker_handle(
                    marker.source_frame,
                    None,
                    frame.frame_to_x(marker_frame),
                    EVENT_TOP,
                    true,
                    cx,
                )]);
            }
        }
    }
    if let Some(target) = &scoped_warp {
        let event = Some(target.event.id);
        for marker in target
            .markers
            .iter()
            .skip(1)
            .take(target.markers.len().saturating_sub(2))
        {
            if held_marker.is_some_and(|(source, _, held_event)| {
                held_event == event && source == marker.source_frame
            }) {
                continue;
            }
            if let Some(marker_frame) = target
                .position(marker.beat)
                .and_then(|pos| frame.frame_at(pos))
                .filter(|marker_frame| frame.root_window.contains(i128::from(*marker_frame)))
            {
                body = body.children([markers::marker_handle(
                    marker.source_frame,
                    event,
                    frame.frame_to_x(marker_frame),
                    EVENT_TOP,
                    true,
                    cx,
                )]);
            }
        }
    }
    if let Some((source_frame, beat, event)) = held_marker {
        let position = if let Some(event) = event {
            scoped_warp
                .as_ref()
                .filter(|target| target.event.id == event)
                .and_then(|target| target.position(beat))
        } else {
            Some(beat.raw())
        };
        if let Some(marker_frame) = position
            .and_then(|pos| frame.frame_at(pos))
            .filter(|marker_frame| frame.root_window.contains(i128::from(*marker_frame)))
        {
            body = body.children([markers::marker_handle(
                source_frame,
                event,
                frame.frame_to_x(marker_frame),
                EVENT_TOP,
                true,
                cx,
            )]);
        }
    }
    if let Some(analysis) = view.audio_detail.event.transients.as_ref()
        && let Some(event) = frame.preview.events.iter().copied().find(|event| {
            event.active
                && view
                    .audio_detail
                    .event
                    .selected
                    .is_none_or(|selected| event.id == selected)
        })
        && transients::supports_root(frame.root)
    {
        let mut next_x = 0.0;
        let scoped = scoped_warp
            .as_ref()
            .filter(|warp| warp.event.id == event.id);
        let scoped_settings = scoped.map(markers::EventWarp::settings);
        let editable = direct_warp_event.is_some() || scoped.is_some();
        let marker_event = scoped.map(|warp| warp.event.id);
        let step = if editable { 8.0 } else { 3.0 } / frame.width.max(1.0);
        let tempo = frame.state.project.tempo_map();
        let bounds_content = content_bounds(frame.root);
        for &source in analysis.frames() {
            if editable
                && (held_marker
                    .is_some_and(|(frame, _, event)| event == marker_event && frame == source)
                    || scoped_settings.as_ref().or(warp).is_some_and(|warp| {
                        warp.markers
                            .binary_search_by_key(&source, |m| m.source_frame)
                            .is_ok()
                    })
                    || source <= frame.root.domain.source_offset)
            {
                continue;
            }
            let position = if let Some((scoped, settings)) = scoped.zip(scoped_settings.as_ref()) {
                settings
                    .beat_for_source_frame(source)
                    .ok()
                    .and_then(|beat| scoped.position(beat))
            } else {
                transients::event_position(frame.root, event, source, tempo)
            };
            let Some(position) = position
                .filter(|position| *position >= bounds_content.0 && *position < bounds_content.1)
            else {
                continue;
            };
            let Some(transient_frame) = frame
                .frame_at(position)
                .filter(|transient_frame| frame.root_window.contains(i128::from(*transient_frame)))
            else {
                continue;
            };
            let x = frame.frame_to_x(transient_frame);
            if x < next_x {
                continue;
            }
            next_x = x + step;
            if editable {
                body = body.children([markers::marker_handle(
                    source,
                    marker_event,
                    x,
                    EVENT_TOP,
                    false,
                    cx,
                )]);
                continue;
            }
            body = body.child(
                div()
                    .debug_selector(|| "audio-event-transient".into())
                    .absolute()
                    .left(relative(x))
                    .top(px(EVENT_TOP))
                    .w(px(1.0))
                    .h(px(6.0))
                    .bg(rgb(active_theme.color(theme::PaletteRole::Muted))),
            );
        }
    }
    body
}
