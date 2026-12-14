//! Peak-only source overview with independent edit and playback cursors.
//! No PCM, file I/O or canonical edits. Edit positions are nearest original
//! frame boundaries, including the end boundary at `source_frames`.
use super::*;
use gpui::{MouseDownEvent, canvas};
use std::{cell::Cell, rc::Rc};

const LOOP_LANE: f32 = 16.;
const RULER_HEIGHT: f32 = 14.0;
#[path = "sampler_boundary.rs"]
mod boundary;
#[path = "sampler_envelope.rs"]
mod envelope;
#[path = "sampler_playhead.rs"]
mod playhead;
pub(in crate::editor) use boundary::{
    cancel as cancel_sampler_boundary, preview as sampler_boundary_preview,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Destination {
    Direct(hex_session::service::SamplerParameterOwner, DeviceId),
    Pad(drum_panel::Target),
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct SourceTarget {
    generation: u64,
    destination: Destination,
    asset: hex_project::AssetId,
    content: hex_project::OriginalSourceFacts,
    frames: u64,
    rate: u32,
}

impl SourceTarget {
    fn resolve(
        view: &EditorView,
        owner: hex_session::service::SamplerParameterOwner,
        device: DeviceId,
    ) -> Option<Self> {
        let state = view.state.as_ref()?;
        let instrument = match owner {
            hex_session::service::SamplerParameterOwner::Track(track)
                if view.selected_track == Some(track)
                    && view.device_panel.owner == Some(DevicePanelOwner::Track(track)) =>
            {
                state.project.track(track)?.instrument()?
            }
            hex_session::service::SamplerParameterOwner::Source(source)
                if super::source_owner_current(view, source) =>
            {
                state.project.native_source(source)?.instrument()
            }
            _ => return None,
        };
        if instrument.id() != device
            || instrument.state().type_id().as_str().ok() != Some("hex.instrument.sampler")
        {
            return None;
        }
        Self::from_state(view, Destination::Direct(owner, device), instrument.state())
    }

    fn from_state(
        view: &EditorView,
        destination: Destination,
        instrument: &NativeDeviceState,
    ) -> Option<Self> {
        let state = view.state.as_ref()?;
        let references = instrument.asset_references();
        if references.len() != 1 {
            return None;
        }
        let asset = state
            .project
            .assets()
            .find(|a| a.id().value() == references[0].asset.value())?;
        let overview = view.sampler_source_overview(asset)?;
        (overview.source_frames() > 0 && overview.sample_rate() > 0).then_some(Self {
            generation: view.project_generation,
            destination,
            asset: asset.id(),
            content: overview.content(),
            frames: overview.source_frames(),
            rate: overview.sample_rate(),
        })
    }

    fn current(self, view: &EditorView) -> bool {
        match self.destination {
            Destination::Direct(owner, device) => Self::resolve(view, owner, device) == Some(self),
            Destination::Pad(pad) => {
                pad.sampler(view)
                    .and_then(|state| Self::from_state(view, self.destination, state))
                    == Some(self)
            }
        }
    }
}

#[derive(Default)]
pub(super) struct CursorState {
    cursor: Option<(SourceTarget, u64)>,
    boundary: Option<boundary::Gesture>,
    playhead: Option<(SourceTarget, Entity<playhead::Playhead>)>,
}

pub(super) fn reconcile_cursor(view: &mut EditorView) {
    boundary::reconcile(view);
    if view
        .device_panel
        .sampler_cursor
        .cursor
        .is_some_and(|(target, _)| !target.current(view))
    {
        view.device_panel.sampler_cursor.cursor = None;
    }
    if view
        .device_panel
        .sampler_cursor
        .playhead
        .as_ref()
        .is_some_and(|(target, _)| !target.current(view))
    {
        view.device_panel.sampler_cursor.playhead = None;
    }
}

fn frame_at_x(x: f32, width: f32, frames: u64) -> Option<u64> {
    hex_widgets::region_frame_at_x(x, width, frames)
}

pub(super) fn render(
    view: &mut EditorView,
    owner: hex_session::service::SamplerParameterOwner,
    device: &hex_project::Device,
    name: &str,
    reverse: bool,
    cx: &mut Context<EditorView>,
) -> Div {
    let target = SourceTarget::resolve(view, owner, device.id());
    render_source(
        view,
        device.state(),
        target,
        name,
        reverse,
        |view, p, cx| view.sampler_display_value(owner, device, p, cx).ok(),
        cx,
    )
}

pub(super) fn render_pad(
    view: &mut EditorView,
    pad: drum_panel::Target,
    child: &NativeDeviceState,
    name: &str,
    reverse: bool,
    cx: &mut Context<EditorView>,
) -> Div {
    let target = SourceTarget::from_state(view, Destination::Pad(pad), child);
    render_source(
        view,
        child,
        target,
        name,
        reverse,
        |view, p, cx| drum_panel::sample::display_value(view, pad, child, p, cx),
        cx,
    )
}

pub(super) fn pad_preview(
    view: &EditorView,
    pad: drum_panel::Target,
) -> Option<(hex_engine::SamplerParameter, f64)> {
    boundary::preview_for(view, Destination::Pad(pad))
}

fn render_source(
    view: &mut EditorView,
    device: &NativeDeviceState,
    target: Option<SourceTarget>,
    name: &str,
    reverse: bool,
    read: impl Fn(&EditorView, hex_engine::SamplerParameter, &Context<EditorView>) -> Option<f64>,
    cx: &mut Context<EditorView>,
) -> Div {
    let shell = div()
        .w_full()
        .min_w_0()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .overflow_hidden()
        .debug_selector(|| "sampler-source-overview".into());
    let (start, end, loop_params, envelope_values, rate_u32, table, asset_id) = {
        let Some(state) = view.state.as_ref() else {
            return shell.child(theme::text("source overview unavailable"));
        };
        let Some(reference) = device
            .asset_references()
            .first()
            .filter(|_| device.asset_references().len() == 1)
        else {
            return shell.child(theme::text("source overview unavailable"));
        };
        let Some(asset) = state
            .project
            .assets()
            .find(|a| a.id().value() == reference.asset.value())
        else {
            return shell.child(theme::text("source overview unavailable"));
        };
        let Some(overview) = view.sampler_source_overview(asset) else {
            return shell.child(theme::text("source overview unavailable or mismatched"));
        };
        let frames = overview.source_frames();
        if frames == 0 {
            return shell.child(theme::text("source overview extent unavailable"));
        }
        let parameter = |p| read(view, p, cx);
        let Some(start) = parameter(hex_engine::SamplerParameter::StartFrame) else {
            return shell.child(theme::text("source region unavailable"));
        };
        let Some(end) = parameter(hex_engine::SamplerParameter::EndFrame) else {
            return shell.child(theme::text("source region unavailable"));
        };
        let loop_params = (
            parameter(hex_engine::SamplerParameter::LoopEnabled),
            parameter(hex_engine::SamplerParameter::LoopStartFrame),
            parameter(hex_engine::SamplerParameter::LoopEndFrame),
            parameter(hex_engine::SamplerParameter::LoopCrossfadeMs).unwrap_or_default(),
        );
        let envelope_values = [
            hex_engine::SamplerParameter::AttackMs,
            hex_engine::SamplerParameter::DecayMs,
            hex_engine::SamplerParameter::SustainPercent,
            hex_engine::SamplerParameter::ReleaseMs,
        ]
        .map(parameter);
        (
            start,
            end,
            loop_params,
            envelope_values,
            overview.sample_rate(),
            state.source_overviews.clone(),
            asset.id(),
        )
    };
    let frames = target.map_or_else(
        || {
            view.state
                .as_ref()
                .and_then(|s| s.project.asset(asset_id))
                .and_then(|a| view.sampler_source_overview(a))
                .map_or(0, |o| o.source_frames())
        },
        |t| t.frames,
    );
    if !start.is_finite() || !end.is_finite() || start < 0.0 || end > frames as f64 {
        return shell.child(theme::text("source region exceeds overview"));
    }
    // Keep the waveform visible during transient inline numeric drags where start >= end.
    let vis_start = start.clamp(0.0, frames.saturating_sub(1) as f64);
    let vis_end = end.clamp((vis_start + 1.0).min(frames as f64), frames as f64);
    let Some(region_span) = hex_widgets::RegionSpan::from_frames(vis_start, vis_end, frames) else {
        return shell.child(theme::text("source region exceeds overview"));
    };
    let rate = f64::from(rate_u32);
    let duration = format!("region {:.3} s", (vis_end - vis_start) / rate);
    let facts = format!(
        "{frames} frames · {rate_u32} hz · {:.3} s",
        frames as f64 / rate
    );

    let cursor = view
        .device_panel
        .sampler_cursor
        .cursor
        .filter(|(key, frame)| Some(*key) == target && *frame <= frames)
        .map(|(_, frame)| frame);
    let hit_bounds = Rc::new(Cell::new(None::<Bounds<Pixels>>));
    let measured_bounds = Rc::clone(&hit_bounds);
    let active_theme = theme::ActiveTheme::get(cx);
    let pointer_entity = cx.entity();
    let overlay = target.and_then(|source| {
        envelope::overlay(
            view,
            source,
            (device, envelope_values),
            region_span,
            reverse,
            Rc::clone(&hit_bounds),
            cx,
        )
    });
    let has_loop_lane = matches!(loop_params, (Some(_), Some(_), Some(_), _));
    let edge_handle_bottom = if has_loop_lane {
        RULER_HEIGHT + LOOP_LANE
    } else {
        RULER_HEIGHT
    };
    let waveform = div()
        .relative()
        .w_full()
        .flex_1()
        .min_h_0()
        .bg(rgb(theme::color_in(
            active_theme,
            theme::PaletteRole::WaveBackground,
        )))
        .when(target.is_some(), |waveform| waveform.cursor_crosshair())
        .debug_selector(|| "sampler-source-waveform".into())
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                let Some(target) = target.filter(|target| target.current(view)) else {
                    return;
                };
                let Some(bounds) = hit_bounds.get() else {
                    return;
                };
                if !bounds.contains(&event.position) {
                    return;
                }
                if boundary::begin(view, target, bounds, event.position, window, cx) {
                    view.focus.focus(window);
                    window.prevent_default();
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                let Some(frame) = frame_at_x(
                    f32::from(event.position.x - bounds.left()),
                    f32::from(bounds.size.width),
                    target.frames,
                ) else {
                    return;
                };
                view.device_panel.sampler_cursor.cursor = Some((target, frame));
                view.focus.focus(window);
                window.prevent_default();
                cx.stop_propagation();
                cx.notify();
            }),
        )
        .child(hex_widgets::region_active_band(
            "sampler-source-active-region",
            region_span,
            RULER_HEIGHT,
            theme::color_in(active_theme, theme::PaletteRole::Surface),
        ))
        .child(
            super::super::overview_waveform::render(
                super::super::overview_waveform::Source::Sampler {
                    table,
                    asset: asset_id,
                },
                Rc::clone(&view.timeline_caches.overview_waveform_cache),
                Some((region_span.start(), region_span.end())),
            )
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .bottom(px(RULER_HEIGHT)),
        )
        .child(source_marker(
            active_theme,
            "sampler-source-start",
            region_span.start(),
            theme::PaletteRole::Primary,
        ))
        .child(source_marker(
            active_theme,
            "sampler-source-end",
            region_span.end(),
            theme::PaletteRole::Primary,
        ))
        .child(boundary::handle(
            true,
            region_span.start(),
            edge_handle_bottom,
            !view.edit_pending(),
        ))
        .child(boundary::handle(
            false,
            region_span.end(),
            edge_handle_bottom,
            !view.edit_pending(),
        ));
    let waveform = if let (Some(enabled), Some(loop_start), Some(loop_end), fade_ms) = loop_params
        && loop_start.is_finite()
        && loop_end.is_finite()
        && let vis_loop_start = loop_start.clamp(0.0, frames.saturating_sub(1) as f64)
        && let vis_loop_end =
            loop_end.clamp((vis_loop_start + 1.0).min(frames as f64), frames as f64)
        && let Some(span) =
            hex_widgets::RegionSpan::from_frames(vis_loop_start, vis_loop_end, frames)
    {
        let color = if enabled == 1. {
            theme::PaletteRole::Secondary
        } else {
            theme::PaletteRole::Muted
        };
        let ink = theme::color_in(active_theme, color);
        let fade = seam_range(
            vis_start..vis_end,
            vis_loop_start..vis_loop_end,
            fade_ms * rate / 1000.,
            reverse,
        );
        let mut lane = div()
            .absolute()
            .left_0()
            .right_0()
            .bottom(px(RULER_HEIGHT))
            .h(px(LOOP_LANE))
            .debug_selector(|| "sampler-loop-lane".into())
            .child(
                hex_widgets::region_active_band("sampler-loop-band", span, 0., ink).opacity(0.18),
            )
            .child(
                div()
                    .absolute()
                    .left(gpui::relative(span.start() as f32))
                    .w(gpui::relative(span.width() as f32))
                    .h(px(2.))
                    .bg(rgb(ink)),
            );
        for (selector, position) in [
            ("sampler-loop-in", span.start()),
            ("sampler-loop-out", span.end()),
        ] {
            lane = lane.child(
                hex_widgets::region_edge_handle(
                    selector,
                    position,
                    0.,
                    hex_widgets::REGION_EDGE_HIT_TOLERANCE_PX * 2.,
                    !view.edit_pending(),
                )
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .left(px(hex_widgets::REGION_EDGE_HIT_TOLERANCE_PX - 3.))
                        .w(px(6.))
                        .h(px(10.))
                        .bg(rgb(ink)),
                ),
            );
        }
        let label = if enabled == 0. {
            "loop off".to_owned()
        } else {
            format!(
                "loop {:.3} s · fade {:.2} ms",
                (loop_end - loop_start) / rate,
                (fade.end - fade.start) * 1000. / rate
            )
        };
        let fade_span = hex_widgets::RegionSpan::from_frames(fade.start, fade.end, frames);
        waveform
            .when_some(fade_span.filter(|_| enabled == 1.), |waveform, span| {
                waveform.child(
                    hex_widgets::region_active_band(
                        "sampler-loop-fade",
                        span,
                        RULER_HEIGHT + LOOP_LANE,
                        ink,
                    )
                    .opacity(0.24),
                )
            })
            .child(source_marker(
                active_theme,
                "sampler-source-loop-start",
                span.start(),
                color,
            ))
            .child(source_marker(
                active_theme,
                "sampler-source-loop-end",
                span.end(),
                color,
            ))
            .child(lane)
            .child(
                div()
                    .absolute()
                    .top(px(3.))
                    .left(px(6.))
                    .px(px(4.))
                    .text_size(px(10.))
                    .line_height(px(14.))
                    .bg(rgb(theme::color_in(
                        active_theme,
                        theme::PaletteRole::WaveBackground,
                    )))
                    .child(theme::text(label)),
            )
    } else {
        waveform
    };
    let waveform = waveform
        .children(overlay)
        .when_some(target, |waveform, source| {
            waveform.child(playhead::overlay(view, source, cx))
        })
        .when_some(cursor, |waveform, frame| {
            waveform.child(source_marker(
                active_theme,
                "sampler-source-cursor",
                frame as f64 / frames as f64,
                theme::PaletteRole::Text,
            ))
        })
        .child(
            canvas(
                move |bounds, _, _| {
                    measured_bounds.set(Some(bounds));
                },
                move |bounds, _, window, cx| {
                    boundary::renew(
                        pointer_entity.read(cx),
                        bounds,
                        pointer_entity.entity_id(),
                        window,
                    );
                },
            )
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .bottom(px(RULER_HEIGHT)),
        )
        .child(
            div()
                .absolute()
                .bottom_0()
                .left_0()
                .right_0()
                .h(px(RULER_HEIGHT))
                .flex()
                .items_center()
                .gap(px(8.0))
                .px(px(3.0))
                .text_size(px(9.0))
                .line_height(px(RULER_HEIGHT))
                .bg(rgb(theme::color_in(
                    active_theme,
                    theme::PaletteRole::WaveBackground,
                )))
                .child(theme::text(duration))
                .child(theme::text("amp · log time"))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_ellipsis()
                        .child(theme::text(hex_session::service::text::verbatim(name))),
                )
                .child(
                    div()
                        .debug_selector(|| "sampler-source-cursor-readout".into())
                        .child(theme::text(
                            cursor.map_or(facts, |frame| cursor_label(frame, rate_u32)),
                        )),
                )
                .child(boundary::cursor_action(
                    view,
                    hex_engine::SamplerParameter::StartFrame,
                    cx,
                ))
                .child(boundary::cursor_action(
                    view,
                    hex_engine::SamplerParameter::EndFrame,
                    cx,
                )),
        );
    shell.child(waveform)
}

fn cursor_label(frame: u64, sample_rate: u32) -> String {
    format!(
        "cursor · {frame} frames · {:.3} s",
        frame as f64 / f64::from(sample_rate)
    )
}
fn source_marker(
    theme: impl theme::ThemeSource,
    selector: &'static str,
    fraction: f64,
    color: theme::PaletteRole,
) -> Div {
    hex_widgets::region_marker(
        selector,
        fraction,
        RULER_HEIGHT,
        theme::color_in(theme, color),
    )
}

#[cfg(test)]
#[path = "sampler_cursor_tests.rs"]
pub(super) mod tests;

// The seam blends pre-roll into the end of the loop in playback order.
// Match the prepared sampler's whole-source-frame rounding and limits.
fn seam_range(
    region: std::ops::Range<f64>,
    looping: std::ops::Range<f64>,
    requested: f64,
    reverse: bool,
) -> std::ops::Range<f64> {
    let available = if reverse {
        region.end - looping.end
    } else {
        looping.start - region.start
    };
    let length = requested
        .round()
        .min(looping.end - looping.start)
        .min(available)
        .max(0.);
    if reverse {
        looping.start..looping.start + length
    } else {
        looping.end - length..looping.end
    }
}
