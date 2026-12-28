//! Peak-only source overview with independent edit and playback cursors.
//! No PCM, file I/O or canonical edits. Edit positions are nearest original
//! frame boundaries, including the end boundary at `source_frames`.
use super::*;
use gpui::{MouseDownEvent, canvas};
use modulators::live_shape;
use std::{cell::Cell, rc::Rc};

const LOOP_LANE: f32 = 16.;
const RULER_HEIGHT: f32 = 18.;
#[path = "sampler_boundary.rs"]
mod boundary;
#[path = "sampler_envelope.rs"]
mod envelope;
#[path = "sampler_playhead.rs"]
mod playhead;
pub(in crate::editor) use boundary::{
    cancel as cancel_sampler_boundary, preview as sampler_boundary_preview,
    slice_preview as sampler_slice_preview,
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
            _ => return None,
        };
        if instrument.id() != device
            || !hex_devices::device_previews::is_sampler(instrument.state().type_id())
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

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ViewRange {
    pub(super) start: f64,
    pub(super) span: f64,
}

impl Default for ViewRange {
    fn default() -> Self {
        Self {
            start: 0.0,
            span: 1.0,
        }
    }
}

impl ViewRange {
    pub(super) fn end(self) -> f64 {
        (self.start + self.span).min(1.0)
    }

    pub(super) fn is_zoomed(self) -> bool {
        self.span < 0.9999
    }

    pub(super) fn zoom_around(self, anchor_norm: f64, factor: f64) -> Self {
        let anchor = anchor_norm.clamp(0.0, 1.0);
        let source_pos = self.start + anchor * self.span;
        let next_span = (self.span * factor).clamp(0.02, 1.0);
        let next_start = (source_pos - anchor * next_span).clamp(0.0, (1.0 - next_span).max(0.0));
        Self {
            start: next_start,
            span: next_span,
        }
    }

    pub(super) fn pan_by(self, delta_view_fraction: f64) -> Self {
        let next_start =
            (self.start + delta_view_fraction * self.span).clamp(0.0, (1.0 - self.span).max(0.0));
        Self {
            start: next_start,
            span: self.span,
        }
    }

    pub(super) fn source_to_view(self, source_frac: f64) -> f64 {
        (source_frac - self.start) / self.span
    }

    pub(super) fn view_to_source(self, view_frac: f64) -> f64 {
        (self.start + view_frac * self.span).clamp(0.0, 1.0)
    }

    fn map_span(self, span: hex_widgets::RegionSpan) -> Option<hex_widgets::RegionSpan> {
        let s = self.source_to_view(span.start()).clamp(0.0, 1.0);
        let e = self.source_to_view(span.end()).clamp(0.0, 1.0);
        (e > s)
            .then(|| {
                hex_widgets::RegionSpan::from_frames(s * 1_000_000.0, e * 1_000_000.0, 1_000_000)
            })
            .flatten()
    }
}

#[derive(Default)]
pub(super) struct CursorState {
    cursor: Option<(SourceTarget, u64)>,
    selected_slice: Option<(SourceTarget, usize)>,
    zoom: Option<(SourceTarget, ViewRange)>,
    snap_zero: bool,
    boundary: Option<boundary::Gesture>,
    playhead: Option<(SourceTarget, Entity<playhead::Playhead>)>,
}

impl CursorState {
    fn view_range_for(&self, target: Option<SourceTarget>) -> ViewRange {
        self.zoom
            .filter(|(t, _)| Some(*t) == target)
            .map_or_else(ViewRange::default, |(_, r)| r)
    }
}

pub(in crate::editor) fn nudge_sampler_cursor(view: &mut EditorView, delta: i64) -> bool {
    let Some((target, frame)) = view
        .device_panel
        .sampler_cursor
        .cursor
        .filter(|(t, _)| t.current(view))
    else {
        return false;
    };
    let next = (frame as i64 + delta).clamp(0, target.frames as i64) as u64;
    view.device_panel.sampler_cursor.cursor = Some((target, next));
    true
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
        .selected_slice
        .is_some_and(|(target, _)| !target.current(view))
    {
        view.device_panel.sampler_cursor.selected_slice = None;
    }
    if view
        .device_panel
        .sampler_cursor
        .zoom
        .is_some_and(|(target, _)| !target.current(view))
    {
        view.device_panel.sampler_cursor.zoom = None;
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

fn frame_at_x(x: f32, width: f32, frames: u64, view_range: ViewRange) -> Option<u64> {
    if !view_range.is_zoomed() {
        return hex_widgets::region_frame_at_x(x, width, frames);
    }
    if !x.is_finite() || !width.is_finite() || width <= 0.0 || frames == 0 {
        return None;
    }
    let view_frac = (f64::from(x) / f64::from(width)).clamp(0.0, 1.0);
    let source_frac = view_range.view_to_source(view_frac);
    Some(((source_frac * frames as f64).round() as u64).min(frames))
}

struct SourceRender<'a> {
    device: &'a NativeDeviceState,
    modulation: Option<live_shape::Subject<'a>>,
    target: Option<SourceTarget>,
    slices: Option<(u8, Vec<usize>)>,
    name: &'a str,
    reverse: bool,
}

pub(super) fn render(
    view: &mut EditorView,
    owner: hex_session::service::SamplerParameterOwner,
    device: &hex_project::Device,
    modulation_view: Option<&NativeDeviceView>,
    name: &str,
    reverse: bool,
    cx: &mut Context<EditorView>,
) -> Div {
    let target = SourceTarget::resolve(view, owner, device.id());
    let slices = view.sampler_display_slices(owner, device);
    render_source(
        view,
        SourceRender {
            device: device.state(),
            modulation: modulation_view
                .map(|view| live_shape::Subject::instrument(device.id(), &view.parameters)),
            target,
            slices,
            name,
            reverse,
        },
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
    let slices = hex_engine::sampler_slices_on_control(child).ok().flatten();
    render_source(
        view,
        SourceRender {
            device: child,
            modulation: None,
            target,
            slices,
            name,
            reverse,
        },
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

/// The modulated region and loop edges, and the modulated envelope.
fn live_layers(
    view: &mut EditorView,
    cx: &mut Context<EditorView>,
    subject: live_shape::Subject<'_>,
    source: SourceTarget,
    layout: envelope::Layout,
) -> [Option<Div>; 2] {
    use hex_engine::SamplerParameter::{EndFrame, LoopEndFrame, LoopStartFrame, StartFrame};
    let view_range = layout.view_range;
    let value = |state: &_, p| hex_engine::sampler_parameter_value_on_control(p, state).ok();
    let frames = source.frames.max(1) as f64;
    let edges = live_shape::placed(
        view,
        cx,
        subject,
        div()
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .bottom(px(RULER_HEIGHT)),
        move |state| {
            // A mode without a loop keeps those two lines out of sight.
            let edge = |p| {
                value(state, p).map_or(-1., |frame| {
                    view_range.source_to_view(frame / frames) as f32
                })
            };
            Some(live_shape::Shape::Marks(
                [StartFrame, EndFrame, LoopStartFrame, LoopEndFrame]
                    .map(edge)
                    .to_vec(),
            ))
        },
    );
    let tab = view
        .device_panel
        .sampler_tabs
        .get(&subject.device())
        .copied()
        .unwrap_or_default();
    let contour = live_shape::placed(
        view,
        cx,
        subject,
        envelope::area(layout.slice.is_some()),
        move |state| {
            let read = |p| value(state, p);
            let timeline = envelope::Timeline::read(source, layout, &read);
            let graph = envelope::Graph::read(tab, state, timeline, layout.reverse, read)?;
            Some(live_shape::Shape::curve(graph.points()))
        },
    );
    [edges, contour]
}

fn render_source(
    view: &mut EditorView,
    input: SourceRender<'_>,
    read: impl Fn(&EditorView, hex_engine::SamplerParameter, &Context<EditorView>) -> Option<f64>,
    cx: &mut Context<EditorView>,
) -> Div {
    let SourceRender {
        device,
        modulation,
        target,
        slices,
        name,
        reverse,
    } = input;
    let shell = div()
        .w_full()
        .min_w_0()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .overflow_hidden()
        .debug_selector(|| "sampler-source-overview".into());
    let (start, end, loop_params, tempo, rate_u32, table, asset_id) = {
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
        (
            start,
            end,
            loop_params,
            state
                .project
                .tempo_map()
                .tempo_at(hex_project::BeatTime::ZERO),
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
    let facts = format!("{frames} frames · {} khz", rate / 1000.);

    let view_range = view.device_panel.sampler_cursor.view_range_for(target);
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
    let visible_region = view_range.map_span(region_span);
    let selected_slice = view
        .device_panel
        .sampler_cursor
        .selected_slice
        .filter(|(t, _)| Some(*t) == target)
        .map(|(_, idx)| idx);
    // A slice key plays just that slice. Preview the base key until a slice is selected.
    let slice = slices.as_ref().and_then(|(_, starts)| {
        let index = selected_slice.filter(|&i| i < starts.len()).unwrap_or(0);
        let start = *starts.get(index)? as f64;
        let end = starts.get(index + 1).map_or(vis_end, |&frame| frame as f64);
        hex_widgets::RegionSpan::from_frames(start, end, frames)
    });
    let layout = envelope::Layout {
        view_range,
        slice,
        reverse,
        bpm: f64::from(tempo.micro_bpm()) / 1_000_000.,
    };
    let timeline =
        target.and_then(|source| envelope::Timeline::read(source, layout, &|p| read(view, p, cx)));
    let tab = target
        .and_then(|source| {
            let id = match source.destination {
                Destination::Direct(_, id) => id,
                Destination::Pad(pad) => pad.device,
            };
            view.device_panel.sampler_tabs.get(&id).copied()
        })
        .unwrap_or_default();
    let region_seconds = (vis_end - vis_start) / rate;
    let duration = match timeline.map(|clock| clock.duration_ms() / 1000.) {
        Some(seconds) if (seconds - region_seconds).abs() >= 0.0005 => {
            let name = if slice.is_some() { "slice" } else { "play" };
            format!("{name} {seconds:.3} s")
        }
        _ => format!("region {region_seconds:.3} s"),
    };
    let overlay = target.and_then(|source| {
        let graph = envelope::Graph::read(tab, device, timeline, reverse, |p| read(view, p, cx))?;
        // Hold the original handle spacing throughout a preview and its pending receipt.
        let reference = if view.device_panel.sampler_cursor.boundary.is_some()
            || view.device_control_pending()
        {
            envelope::Graph::read(tab, device, timeline, reverse, |p| {
                hex_engine::sampler_parameter_value_on_control(p, device).ok()
            })
            .unwrap_or(graph)
        } else {
            graph
        };
        Some(envelope::overlay(
            view,
            source,
            graph,
            reference,
            slices.is_some(),
            Rc::clone(&hit_bounds),
            cx,
        ))
    });
    let live = modulation
        .zip(target)
        .map(|(subject, source)| live_layers(view, cx, subject, source, layout));
    let has_loop_lane = matches!(loop_params, (Some(_), Some(_), Some(_), _));
    let edge_handle_bottom = if has_loop_lane {
        RULER_HEIGHT + LOOP_LANE
    } else {
        RULER_HEIGHT
    };
    let right_click_bounds = Rc::clone(&hit_bounds);
    let wheel_bounds = Rc::clone(&hit_bounds);
    let right_click_slices = slices.as_ref().map(|(_, s)| s.clone());
    let dbl_click_slice_mode = slices.is_some();
    let sample_path = view
        .state
        .as_ref()
        .and_then(|s| s.project.asset(asset_id))
        .map(|a| a.path().to_path_buf());
    let auditioning = sample_path
        .as_deref()
        .is_some_and(|path| view.relink_candidate_playing(path));
    let drag_readout = target.and_then(|source| boundary::drag_readout(view, source.destination));
    let snap_zero = view.device_panel.sampler_cursor.snap_zero;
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
        .on_scroll_wheel(
            cx.listener(move |view, event: &gpui::ScrollWheelEvent, _, cx| {
                let Some(target) = target.filter(|target| target.current(view)) else {
                    return;
                };
                let delta = event.delta.pixel_delta(px(16.0));
                let dx = f32::from(delta.x);
                let dy = f32::from(delta.y);
                let current = view
                    .device_panel
                    .sampler_cursor
                    .view_range_for(Some(target));
                let next = if event.modifiers.shift || dx.abs() > dy.abs() {
                    let pan = if dx.abs() > dy.abs() { -dx } else { -dy };
                    current.pan_by(f64::from(pan) / 240.0)
                } else if dy.abs() > 0.01 {
                    let anchor = wheel_bounds
                        .get()
                        .filter(|b| b.size.width > px(0.0))
                        .map_or(0.5, |b| {
                            (f64::from(f32::from(event.position.x - b.left()))
                                / f64::from(f32::from(b.size.width)))
                            .clamp(0.0, 1.0)
                        });
                    let factor = if dy > 0.0 { 0.8 } else { 1.25 };
                    current.zoom_around(anchor, factor)
                } else {
                    current
                };
                if next != current {
                    view.device_panel.sampler_cursor.zoom = Some((target, next));
                    cx.stop_propagation();
                    cx.notify();
                }
            }),
        )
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
                let current_view = view
                    .device_panel
                    .sampler_cursor
                    .view_range_for(Some(target));
                if boundary::begin(view, target, bounds, event, current_view, window, cx) {
                    view.focus.focus(window);
                    window.prevent_default();
                    cx.stop_propagation();
                    cx.notify();
                    return;
                }
                if dbl_click_slice_mode
                    && event.click_count >= 2
                    && !view.device_control_pending()
                    && let Destination::Direct(owner, device_id) = target.destination
                    && let Some(frame) = frame_at_x(
                        f32::from(event.position.x - bounds.left()),
                        f32::from(bounds.size.width),
                        target.frames,
                        current_view,
                    )
                {
                    view.submit_sampler_slice_edit(
                        owner,
                        device_id,
                        hex_engine::SamplerSliceEdit::Add {
                            frame: frame as usize,
                        },
                    );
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
                    current_view,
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
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                let Some(target) = target.filter(|target| target.current(view)) else {
                    return;
                };
                let Destination::Direct(owner, device_id) = target.destination else {
                    return;
                };
                let Some(bounds) = right_click_bounds.get() else {
                    return;
                };
                let Some(starts) = right_click_slices.as_ref() else {
                    return;
                };
                if !bounds.contains(&event.position) || view.device_control_pending() {
                    return;
                }
                let current_view = view
                    .device_panel
                    .sampler_cursor
                    .view_range_for(Some(target));
                let x = f32::from(event.position.x - bounds.left());
                let width = f32::from(bounds.size.width);
                if let Some(index) =
                    boundary::hit_test_slice_marker(starts, target.frames, current_view, x, width)
                {
                    view.device_panel.sampler_cursor.selected_slice = None;
                    view.submit_sampler_slice_edit(
                        owner,
                        device_id,
                        hex_engine::SamplerSliceEdit::Remove { index },
                    );
                    view.focus.focus(window);
                    window.prevent_default();
                    cx.stop_propagation();
                    cx.notify();
                }
            }),
        )
        .when_some(visible_region, |wf, span| {
            wf.child(hex_widgets::region_active_band(
                "sampler-source-active-region",
                span,
                RULER_HEIGHT,
                theme::color_in(active_theme, theme::PaletteRole::Surface),
            ))
        })
        .child(
            super::super::overview_waveform::render_zoomed(
                super::super::overview_waveform::Source::Sampler {
                    table,
                    asset: asset_id,
                },
                Rc::clone(&view.timeline_caches.overview_waveform_cache),
                Some((region_span.start(), region_span.end())),
                (view_range.start, view_range.end()),
            )
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .bottom(px(RULER_HEIGHT)),
        );
    let start_view = view_range.source_to_view(region_span.start());
    let end_view = view_range.source_to_view(region_span.end());
    let waveform = waveform
        .when((0.0..=1.0).contains(&start_view), |wf| {
            wf.child(source_marker(
                active_theme,
                "sampler-source-start",
                start_view,
                theme::PaletteRole::Primary,
            ))
            .child(boundary::handle(
                active_theme,
                true,
                start_view,
                edge_handle_bottom,
                !view.device_control_pending(),
            ))
        })
        .when((0.0..=1.0).contains(&end_view), |wf| {
            wf.child(source_marker(
                active_theme,
                "sampler-source-end",
                end_view,
                theme::PaletteRole::Primary,
            ))
            .child(boundary::handle(
                active_theme,
                false,
                end_view,
                edge_handle_bottom,
                !view.device_control_pending(),
            ))
        });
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
        let loop_start_view = view_range.source_to_view(span.start());
        let loop_end_view = view_range.source_to_view(span.end());
        let vis_loop_span = view_range.map_span(span);
        let mut lane = div()
            .absolute()
            .left_0()
            .right_0()
            .bottom(px(RULER_HEIGHT))
            .h(px(LOOP_LANE))
            .debug_selector(|| "sampler-loop-lane".into())
            .when_some(vis_loop_span, |lane, lspan| {
                lane.child(
                    hex_widgets::region_active_band("sampler-loop-band", lspan, 0., ink)
                        .opacity(if enabled == 1. { 0.16 } else { 0.045 }),
                )
                .child(
                    div()
                        .absolute()
                        .left(gpui::relative(lspan.start() as f32))
                        .w(gpui::relative(lspan.width() as f32))
                        .h(px(1.))
                        .bg(gpui::Hsla::from(rgb(ink)).opacity(if enabled == 1. {
                            0.9
                        } else {
                            0.45
                        })),
                )
            });
        for (selector, position) in [
            ("sampler-loop-in", loop_start_view),
            ("sampler-loop-out", loop_end_view),
        ] {
            if !(0.0..=1.0).contains(&position) {
                continue;
            }
            lane = lane.child(
                hex_widgets::region_edge_handle(
                    selector,
                    position,
                    0.,
                    hex_widgets::REGION_EDGE_HIT_TOLERANCE_PX * 2.,
                    !view.device_control_pending(),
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
        if enabled == 1.0 {
            let xfade_frame = if reverse { fade.end } else { fade.start };
            let xfade_pos = view_range.source_to_view(xfade_frame / frames as f64);
            if (0.0..=1.0).contains(&xfade_pos) {
                lane = lane.child(
                    div()
                        .debug_selector(|| "sampler-loop-crossfade-handle".into())
                        .absolute()
                        .bottom_0()
                        .h(px(6.))
                        .left(gpui::relative(xfade_pos as f32))
                        .ml(px(-hex_widgets::REGION_EDGE_HIT_TOLERANCE_PX))
                        .w(px(hex_widgets::REGION_EDGE_HIT_TOLERANCE_PX * 2.))
                        .when(!view.device_control_pending(), |el| el.cursor_col_resize())
                        .child(
                            div()
                                .absolute()
                                .bottom_0()
                                .left(px(hex_widgets::REGION_EDGE_HIT_TOLERANCE_PX - 2.))
                                .w(px(4.))
                                .h(px(6.))
                                .bg(rgb(theme::color_in(
                                    active_theme,
                                    theme::PaletteRole::WarmAccent,
                                ))),
                        ),
                );
            }
        }
        if enabled == 1.
            && let Some(visible) = vis_loop_span
        {
            // The lane and the ruler measure playback. The controls retain source units.
            let frame_ms = timeline.map_or(1000. / rate, |clock| {
                clock.duration_ms() / (vis_end - vis_start)
            });
            let loop_seconds = (vis_loop_end - vis_loop_start) * frame_ms / 1000.;
            let fade_ms = (fade.end - fade.start) * frame_ms;
            let label = format!("loop {loop_seconds:.3} s · fade {fade_ms:.2} ms");
            lane = lane.child(
                div()
                    .debug_selector(|| "sampler-loop-info".into())
                    .absolute()
                    .left(gpui::relative(visible.start() as f32))
                    .w(gpui::relative(visible.width() as f32))
                    .top_0()
                    .bottom_0()
                    .px(px(9.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .overflow_hidden()
                    .text_size(px(9.))
                    .line_height(px(13.))
                    .text_color(rgb(ink))
                    .child(
                        div()
                            .debug_selector(|| format!("sampler-{label}"))
                            .truncate()
                            .child(theme::text(label)),
                    ),
            );
        }
        let fade_span = hex_widgets::RegionSpan::from_frames(fade.start, fade.end, frames)
            .and_then(|s| view_range.map_span(s));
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
            .when((0.0..=1.0).contains(&loop_start_view), |wf| {
                wf.child(source_marker(
                    active_theme,
                    "sampler-source-loop-start",
                    loop_start_view,
                    color,
                ))
            })
            .when((0.0..=1.0).contains(&loop_end_view), |wf| {
                wf.child(source_marker(
                    active_theme,
                    "sampler-source-loop-end",
                    loop_end_view,
                    color,
                ))
            })
            .child(lane)
    } else {
        waveform
    };
    let waveform = if let Some((base_note, ref starts)) = slices {
        let region_end_usize = vis_end.round().max(0.0) as usize;
        let mut wf = waveform;
        for (i, &slice_start) in starts.iter().enumerate() {
            let slice_end = starts.get(i + 1).copied().unwrap_or(region_end_usize);
            if let Some(span) = hex_widgets::RegionSpan::from_frames(
                slice_start as f64,
                slice_end.max(slice_start + 1).min(frames as usize) as f64,
                frames,
            )
            .and_then(|s| view_range.map_span(s))
            {
                let band_role = if selected_slice == Some(i) {
                    theme::PaletteRole::WarmAccent
                } else if i % 2 == 0 {
                    theme::PaletteRole::Secondary
                } else {
                    theme::PaletteRole::Primary
                };
                let band_alpha = if selected_slice == Some(i) {
                    0.18
                } else {
                    0.07
                };
                let region_selector = format!("sampler-slice-region-{i}");
                wf = wf.child(
                    hex_widgets::region_active_band(
                        "sampler-slice-region",
                        span,
                        RULER_HEIGHT,
                        theme::color_in(active_theme, band_role),
                    )
                    .debug_selector(move || region_selector.clone())
                    .opacity(band_alpha),
                );
            }
            let raw_fraction = (slice_start as f64 / frames as f64).clamp(0.0, 1.0);
            if raw_fraction < view_range.start || raw_fraction > view_range.end() {
                continue;
            }
            let fraction = view_range.source_to_view(raw_fraction);
            let marker_role = if selected_slice == Some(i) {
                theme::PaletteRole::WarmAccent
            } else {
                theme::PaletteRole::Secondary
            };
            if i > 0 {
                let marker_selector = format!("sampler-slice-marker-{i}");
                let handle_selector = format!("sampler-slice-handle-{i}");
                wf = wf
                    .child(
                        hex_widgets::region_marker(
                            "sampler-slice-marker",
                            fraction,
                            RULER_HEIGHT,
                            theme::color_in(active_theme, marker_role),
                        )
                        .debug_selector(move || marker_selector.clone()),
                    )
                    .child(
                        hex_widgets::region_edge_handle(
                            "sampler-slice-handle",
                            fraction,
                            RULER_HEIGHT,
                            hex_widgets::REGION_EDGE_HIT_TOLERANCE_PX * 2.0,
                            !view.device_control_pending(),
                        )
                        .debug_selector(move || handle_selector.clone()),
                    );
            }
            let note = base_note.saturating_add(i.min(127) as u8).min(127);
            let badge_label = format!("s{} {}", i + 1, super::note_name(note));
            let label_selector = format!("sampler-slice-label-{i}");
            let label_bg = theme::color_in(active_theme, theme::PaletteRole::WaveBackground);
            let label_fg = theme::color_in(active_theme, marker_role);
            wf = wf.child(
                div()
                    .id(ElementId::Name(label_selector.clone().into()))
                    .debug_selector(move || label_selector.clone())
                    .absolute()
                    .top(px(2.))
                    .left(gpui::relative(fraction as f32))
                    .ml(px(2.))
                    .px(px(3.))
                    .text_size(px(9.))
                    .line_height(px(12.))
                    .bg(rgb(label_bg))
                    .text_color(rgb(label_fg))
                    .cursor_pointer()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, _, window, cx| {
                            if let Some(t) = target.filter(|t| t.current(view)) {
                                view.device_panel.sampler_cursor.selected_slice = Some((t, i));
                                view.focus.focus(window);
                                window.prevent_default();
                                cx.stop_propagation();
                                cx.notify();
                            }
                        }),
                    )
                    .child(theme::text(badge_label)),
            );
        }
        wf
    } else {
        waveform
    };
    let slice_actions = target.zip(slices.as_ref()).map(|(source, (_, starts))| {
        let region_start_usize = vis_start.round().max(0.0) as usize;
        let region_end_usize = vis_end.round().max(0.0) as usize;
        (
            boundary::slice_add_action(
                view,
                source,
                starts,
                region_start_usize,
                region_end_usize,
                cx,
            ),
            boundary::slice_remove_action(view, source, starts.len(), cx),
        )
    });
    let direct_owner = target.and_then(|t| match t.destination {
        Destination::Direct(owner, device_id) => Some((owner, device_id)),
        Destination::Pad(_) => None,
    });
    let zero_style = {
        let mut s = theme::action_style(&*cx);
        if snap_zero {
            s.background = theme::color_in(active_theme, theme::PaletteRole::Secondary);
            s.text = theme::readable_text(s.background, s.text);
        }
        s
    };
    let audition_style = {
        let mut s = theme::action_style(&*cx);
        if auditioning {
            s.background = theme::color_in(active_theme, theme::PaletteRole::WarmAccent);
            s.text = theme::readable_text(s.background, s.text);
        }
        s
    };
    let ruler_btn = |id: &'static str, label: &'static str, style: hex_widgets::ActionStyle| {
        hex_widgets::action(theme::text(label), style)
            .id(id)
            .debug_selector(move || id.into())
            .px(px(5.))
            .h(px(RULER_HEIGHT))
            .min_w(px(19.))
            .text_size(px(10.))
            .tooltip(move |_, cx| {
                let description = match id {
                    "sampler-audition" => "audition the source sample",
                    "sampler-zoom-out" => "zoom out",
                    "sampler-zoom-in" => "zoom in",
                    "sampler-pan-left" => "pan left",
                    "sampler-pan-right" => "pan right",
                    "sampler-zoom-reset" => "fit the whole sample",
                    "sampler-zero-snap-toggle" => "snap trim edges to zero crossings",
                    "sampler-replace" => "preview replacements in the browser",
                    "sampler-file-picker" => "load a sample from disk",
                    "sampler-clear-sample" => "remove the sample from this device",
                    _ => label,
                };
                cx.new(|_| crate::editor::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::Identification,
                    description: theme::text(description),
                })
                .into()
            })
    };
    let separator = || {
        div()
            .flex_shrink_0()
            .w(px(1.))
            .h(px(12.))
            .mx(px(3.))
            .bg(rgb(active_theme.color(theme::PaletteRole::Border)))
    };
    let waveform = waveform
        .when_some(
            timeline.filter(|_| slices.is_none() && tab != chain_render::sampler::SamplerTab::Mod),
            |waveform, clock| {
                waveform.children(clock.ticks().map(|(x, ms)| {
                    // Reserve the middle of the scale for the gesture's exact readout.
                    let show_label = drag_readout.is_none() || !(0.40..0.66).contains(&x);
                    time_mark(active_theme, x, ms, clock.duration_ms(), show_label)
                }))
            },
        )
        .children(overlay)
        .children(live.into_iter().flatten().flatten())
        .when_some(target, |waveform, source| {
            waveform.child(playhead::overlay(view, source, view_range, cx))
        })
        .when_some(cursor, |waveform, frame| {
            let pos = view_range.source_to_view(frame as f64 / frames as f64);
            if (0.0..=1.0).contains(&pos) {
                waveform.child(source_marker(
                    active_theme,
                    "sampler-source-cursor",
                    pos,
                    theme::PaletteRole::Text,
                ))
            } else {
                waveform
            }
        })
        .when_some(drag_readout, |waveform, readout| {
            waveform.child(
                div()
                    .debug_selector(|| "sampler-drag-readout".into())
                    .absolute()
                    .top(px(3.))
                    .left(gpui::relative(0.5))
                    .ml(px(-80.))
                    .px(px(5.))
                    .text_size(px(10.))
                    .line_height(px(14.))
                    .bg(rgb(theme::color_in(
                        active_theme,
                        theme::PaletteRole::WaveBackground,
                    )))
                    .text_color(rgb(theme::color_in(
                        active_theme,
                        theme::PaletteRole::WarmAccent,
                    )))
                    .child(theme::text(readout)),
            )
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
                .debug_selector(|| "sampler-source-tools".into())
                .h(px(RULER_HEIGHT))
                .flex()
                .items_center()
                .gap(px(2.))
                .text_size(px(10.))
                .line_height(px(RULER_HEIGHT))
                .bg(rgb(theme::color_in(
                    active_theme,
                    theme::PaletteRole::WaveBackground,
                )))
                .when_some(sample_path, |ruler, path| {
                    ruler.child(
                        ruler_btn(
                            "sampler-audition",
                            if auditioning { "■" } else { "▶" },
                            audition_style,
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |view, _, window, cx| {
                                window.prevent_default();
                                cx.stop_propagation();
                                view.toggle_sampler_audition(path.clone(), cx);
                                view.focus.focus(window);
                            }),
                        ),
                    )
                })
                .child(
                    div()
                        .debug_selector(|| "sampler-source-name".into())
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(theme::text(hex_session::service::text::verbatim(name))),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_color(rgb(active_theme.color(theme::PaletteRole::Secondary)))
                        .debug_selector(|| format!("sampler-duration-{duration}"))
                        .child(theme::text(duration)),
                )
                .child(separator())
                .child(
                    div()
                        .debug_selector(|| "sampler-source-cursor-readout".into())
                        .text_color(rgb(active_theme.color(if cursor.is_some() {
                            theme::PaletteRole::Text
                        } else {
                            theme::PaletteRole::Muted
                        })))
                        .child(theme::text(
                            cursor.map_or(facts, |frame| cursor_label(frame, rate_u32)),
                        )),
                )
                .child(separator())
                .when_some(target, |ruler, source| {
                    let action_style = theme::action_style(&*cx);
                    ruler
                        .child(
                            ruler_btn("sampler-zoom-out", "−", action_style)
                                .when(!view_range.is_zoomed(), |b| b.opacity(0.4))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |view, _, window, cx| {
                                        window.prevent_default();
                                        cx.stop_propagation();
                                        let cur = view
                                            .device_panel
                                            .sampler_cursor
                                            .view_range_for(Some(source));
                                        view.device_panel.sampler_cursor.zoom =
                                            Some((source, cur.zoom_around(0.5, 1.5)));
                                        view.focus.focus(window);
                                        cx.notify();
                                    }),
                                ),
                        )
                        .child(
                            ruler_btn("sampler-zoom-in", "+", action_style).on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |view, _, window, cx| {
                                    window.prevent_default();
                                    cx.stop_propagation();
                                    let cur = view
                                        .device_panel
                                        .sampler_cursor
                                        .view_range_for(Some(source));
                                    view.device_panel.sampler_cursor.zoom =
                                        Some((source, cur.zoom_around(0.5, 0.5)));
                                    view.focus.focus(window);
                                    cx.notify();
                                }),
                            ),
                        )
                        .when(view_range.is_zoomed(), |r| {
                            r.child(
                                ruler_btn("sampler-pan-left", "<", action_style).on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |view, _, window, cx| {
                                        window.prevent_default();
                                        cx.stop_propagation();
                                        let cur = view
                                            .device_panel
                                            .sampler_cursor
                                            .view_range_for(Some(source));
                                        view.device_panel.sampler_cursor.zoom =
                                            Some((source, cur.pan_by(-0.25)));
                                        view.focus.focus(window);
                                        cx.notify();
                                    }),
                                ),
                            )
                            .child(
                                ruler_btn("sampler-pan-right", ">", action_style).on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |view, _, window, cx| {
                                        window.prevent_default();
                                        cx.stop_propagation();
                                        let cur = view
                                            .device_panel
                                            .sampler_cursor
                                            .view_range_for(Some(source));
                                        view.device_panel.sampler_cursor.zoom =
                                            Some((source, cur.pan_by(0.25)));
                                        view.focus.focus(window);
                                        cx.notify();
                                    }),
                                ),
                            )
                            .child(
                                ruler_btn("sampler-zoom-reset", "fit", action_style).on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |view, _, window, cx| {
                                        window.prevent_default();
                                        cx.stop_propagation();
                                        view.device_panel.sampler_cursor.zoom = None;
                                        view.focus.focus(window);
                                        cx.notify();
                                    }),
                                ),
                            )
                        })
                })
                .child(separator())
                .child(
                    ruler_btn("sampler-zero-snap-toggle", "snap zero", zero_style).on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|view, _, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                            view.device_panel.sampler_cursor.snap_zero =
                                !view.device_panel.sampler_cursor.snap_zero;
                            view.focus.focus(window);
                            cx.notify();
                        }),
                    ),
                )
                .when_some(slice_actions, |ruler, (add, remove)| {
                    ruler
                        .children(target.and_then(|source| boundary::chop_action(view, source, cx)))
                        .child(add)
                        .child(remove)
                })
                .child(boundary::cursor_action(
                    view,
                    hex_engine::SamplerParameter::StartFrame,
                    cx,
                ))
                .child(boundary::cursor_action(
                    view,
                    hex_engine::SamplerParameter::EndFrame,
                    cx,
                ))
                .when_some(direct_owner, |ruler, (owner, device_id)| {
                    let action_style = theme::action_style(&*cx);
                    ruler
                        .child(separator())
                        .when_some(
                            view.sampler_replace_button(owner, device_id),
                            |row, active| {
                                let mut style = action_style;
                                if active {
                                    style.background = theme::color_in(
                                        active_theme,
                                        theme::PaletteRole::Secondary,
                                    );
                                    style.text = theme::readable_text(style.background, style.text);
                                }
                                row.child(
                                    ruler_btn("sampler-replace", "replace", style).on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |view, _, window, cx| {
                                            window.prevent_default();
                                            cx.stop_propagation();
                                            view.toggle_sampler_replacement(
                                                owner, device_id, window, cx,
                                            );
                                        }),
                                    ),
                                )
                            },
                        )
                        .child(
                            ruler_btn("sampler-file-picker", "load", action_style).on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |view, _, window, cx| {
                                    window.prevent_default();
                                    cx.stop_propagation();
                                    view.focus.focus(window);
                                    view.prompt_sampler_file_picker(owner, device_id, cx);
                                }),
                            ),
                        )
                        .child(
                            ruler_btn("sampler-clear-sample", "clear", action_style).on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |view, _, window, cx| {
                                    window.prevent_default();
                                    cx.stop_propagation();
                                    view.focus.focus(window);
                                    view.submit_sampler_clear(owner, device_id);
                                    cx.notify();
                                }),
                            ),
                        )
                }),
        );
    shell.child(waveform)
}

fn time_mark(
    active: theme::ActiveTheme,
    x: f32,
    ms: f64,
    duration_ms: f64,
    show_label: bool,
) -> Div {
    let micros = (ms * 1000.).round() as u64;
    let label = if duration_ms < 1. {
        format!("{micros} μs")
    } else if duration_ms < 1000. {
        format!("{} ms", micros as f64 / 1000.)
    } else {
        format!("{} s", micros as f64 / 1_000_000.)
    };
    let muted = rgb(active.color(theme::PaletteRole::Muted));
    div()
        .absolute()
        .left(gpui::relative(x))
        .top_0()
        .bottom(px(RULER_HEIGHT))
        .w(px(1.))
        .debug_selector(move || format!("sampler-time-us-{micros}"))
        .bg(gpui::Hsla::from(muted).opacity(0.13))
        .child(div().w(px(1.)).h(px(4.)).bg(muted))
        .when(show_label, |mark| {
            mark.child(
                div()
                    .absolute()
                    .top(px(2.))
                    .right(px(3.))
                    .text_size(px(9.))
                    .line_height(px(12.))
                    .whitespace_nowrap()
                    .text_color(muted)
                    .px(px(2.))
                    .bg(
                        gpui::Hsla::from(rgb(active.color(theme::PaletteRole::WaveBackground)))
                            .opacity(0.82),
                    )
                    .child(theme::text(label)),
            )
        })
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
