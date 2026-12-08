//! In-place per-track visual feedback during parallel whole-track bounce.
//!
//! Existing clips on bounced tracks dim immediately when whole-track bounce
//! starts. As parallel workers render each track, its Arrangement span fills
//! left-to-right with a live bounced clip preview and peak bars, paired with a
//! compact track-header progress bar and right-edge status badge. Display state
//! retires in the exact receive that installs the adopted or refused terminal.
use super::*;
use gpui::{
    Div, InteractiveElement, ParentElement, Styled, canvas, div, prelude::FluentBuilder, px,
    relative, rgb,
};
use hex_project::{BounceSource, BounceTarget, BounceTrack, ClipFlavor, Project, Track, TrackId};
use hex_session::service::{BOUNCE_PREVIEW_BINS, BounceItemProgress, BounceItemState};
use std::collections::{BTreeMap, BTreeSet};

/// Opacity applied to existing Arrangement clips while their track is bouncing in place.
pub(in crate::editor) const BOUNCE_DIMMED_CLIP_OPACITY: f32 = 0.26;

#[derive(Clone, Debug)]
pub(in crate::editor) struct BounceTrackVisual {
    pub(in crate::editor) arrangement_span: Option<(u64, u64)>,
    pub(in crate::editor) arrangement_item: Option<usize>,
    pub(in crate::editor) item_indices: Vec<usize>,
    pub(in crate::editor) clear_only: bool,
}

#[derive(Clone, Debug)]
pub(in crate::editor) struct InPlaceBounceDisplay {
    pub(in crate::editor) project_generation: u64,
    pub(in crate::editor) tracks: BTreeMap<TrackId, BounceTrackVisual>,
    /// Descendants of bouncing groups that dim while their group collapses.
    pub(in crate::editor) dimmed_descendants: BTreeSet<TrackId>,
}

impl InPlaceBounceDisplay {
    /// Capture per-track visual metadata from a validated whole-track bounce plan.
    pub(in crate::editor) fn from_plan(
        project_generation: u64,
        project: &Project,
        target: &BounceTarget,
        plan: &[BounceTrack],
    ) -> Option<Self> {
        let selected_ids: &[TrackId] = match target {
            BounceTarget::Track(id) => std::slice::from_ref(id),
            BounceTarget::Tracks(ids) => ids,
            _ => return None,
        };
        let mut tracks: BTreeMap<TrackId, BounceTrackVisual> = BTreeMap::new();
        for (index, item) in plan.iter().enumerate() {
            let entry = tracks
                .entry(item.track)
                .or_insert_with(|| BounceTrackVisual {
                    arrangement_span: None,
                    arrangement_item: None,
                    item_indices: Vec::new(),
                    clear_only: false,
                });
            entry.item_indices.push(index);
            if item.source == BounceSource::Arrangement && item.end > item.start {
                entry.arrangement_span = Some((item.start, item.end));
                entry.arrangement_item = Some(index);
            }
        }
        let selected: BTreeSet<_> = selected_ids.iter().copied().collect();
        let has_selected_ancestor = |mut parent: Option<TrackId>| {
            while let Some(group) = parent {
                if selected.contains(&group) {
                    return true;
                }
                parent = project.track(group).and_then(Track::parent_group);
            }
            false
        };
        for track in project.tracks() {
            let id = track.id();
            if tracks.contains_key(&id)
                || !selected.contains(&id)
                || has_selected_ancestor(track.parent_group())
                || track.is_group()
            {
                continue;
            }
            if !track.clips().is_empty() || !track.midi_clips().is_empty() {
                tracks.insert(
                    id,
                    BounceTrackVisual {
                        arrangement_span: None,
                        arrangement_item: None,
                        item_indices: Vec::new(),
                        clear_only: true,
                    },
                );
            }
        }
        let mut dimmed_descendants = BTreeSet::new();
        for &id in tracks.keys() {
            if project.track(id).is_some_and(Track::is_group)
                && let Ok(members) = project.group_bounce_tracks(id)
                && let Some((_, children)) = members.split_first()
            {
                dimmed_descendants.extend(children.iter().map(Track::id));
            }
        }
        (!tracks.is_empty()).then_some(Self {
            project_generation,
            tracks,
            dimmed_descendants,
        })
    }
}

#[derive(Clone, Debug)]
pub(in crate::editor) struct BounceTrackProgress {
    pub(in crate::editor) state: BounceItemState,
    pub(in crate::editor) fraction: f32,
    pub(in crate::editor) arrangement_span: Option<(u64, u64)>,
    pub(in crate::editor) arrangement_fill_fraction: f32,
    pub(in crate::editor) filled_bins: usize,
    pub(in crate::editor) peaks: [u8; BOUNCE_PREVIEW_BINS],
    pub(in crate::editor) clear_only: bool,
    pub(in crate::editor) cancelling: bool,
}

impl BounceTrackProgress {
    fn badge_label(&self) -> String {
        if self.cancelling {
            "cancelling".to_owned()
        } else if self.clear_only {
            "clearing".to_owned()
        } else {
            match self.state {
                BounceItemState::Queued => "queued".to_owned(),
                BounceItemState::Active => {
                    let pct = (self.fraction * 100.0).round().clamp(0.0, 99.0) as u32;
                    format!("{pct}%")
                }
                BounceItemState::Done => "done".to_owned(),
            }
        }
    }
}

impl EditorView {
    pub(in crate::editor) fn is_track_in_active_bounce(&self, track_id: TrackId) -> bool {
        self.persistence.bounce_control.is_some()
            && self
                .persistence
                .in_place_bounce
                .as_ref()
                .is_some_and(|display| {
                    display.project_generation == self.project_generation
                        && (display.tracks.contains_key(&track_id)
                            || display.dimmed_descendants.contains(&track_id))
                })
    }

    pub(in crate::editor) fn is_track_bouncing_in_place(&self, track_id: TrackId) -> bool {
        self.is_track_in_active_bounce(track_id)
            || self.persistence.queued_bounces.iter().any(|queued| {
                queued.in_place_display.as_ref().is_some_and(|display| {
                    display.project_generation == self.project_generation
                        && (display.tracks.contains_key(&track_id)
                            || display.dimmed_descendants.contains(&track_id))
                })
            })
    }

    pub(in crate::editor) fn in_place_bounce_track(
        &self,
        track_id: TrackId,
    ) -> Option<BounceTrackProgress> {
        if let Some(control) = self.persistence.bounce_control.as_ref()
            && let Some(display) = self.persistence.in_place_bounce.as_ref()
            && display.project_generation == self.project_generation
            && let Some(visual) = display.tracks.get(&track_id)
        {
            return Some(Self::active_bounce_track_progress(control, visual));
        }
        let visual = self.persistence.queued_bounces.iter().find_map(|queued| {
            let display = queued.in_place_display.as_ref()?;
            (display.project_generation == self.project_generation)
                .then(|| display.tracks.get(&track_id))
                .flatten()
        })?;
        let cancelling = self
            .persistence
            .bounce_control
            .as_ref()
            .is_some_and(hex_session::service::ExportControl::is_cancelled);
        Some(BounceTrackProgress {
            state: BounceItemState::Queued,
            fraction: 0.0,
            arrangement_span: visual.arrangement_span,
            arrangement_fill_fraction: 0.0,
            filled_bins: 0,
            peaks: [0; BOUNCE_PREVIEW_BINS],
            clear_only: visual.clear_only,
            cancelling,
        })
    }

    fn active_bounce_track_progress(
        control: &hex_session::service::ExportControl,
        visual: &BounceTrackVisual,
    ) -> BounceTrackProgress {
        let cancelling = control.is_cancelled();
        if visual.clear_only {
            return BounceTrackProgress {
                state: BounceItemState::Queued,
                fraction: 0.0,
                arrangement_span: None,
                arrangement_fill_fraction: 0.0,
                filled_bins: 0,
                peaks: [0; BOUNCE_PREVIEW_BINS],
                clear_only: true,
                cancelling,
            };
        }
        let mut all_done = !visual.item_indices.is_empty();
        let mut any_started = false;
        let mut fraction_sum = 0.0_f32;
        let mut arrangement_progress: Option<BounceItemProgress> = None;
        for &index in &visual.item_indices {
            let item = control.bounce_item_progress(index);
            match item.state {
                BounceItemState::Queued => all_done = false,
                BounceItemState::Active => {
                    all_done = false;
                    any_started = true;
                }
                BounceItemState::Done => {
                    any_started = true;
                }
            }
            fraction_sum += item.fraction;
            if visual.arrangement_item == Some(index) {
                arrangement_progress = Some(item);
            }
        }
        let count = visual.item_indices.len().max(1) as f32;
        let (state, fraction) = if all_done {
            (BounceItemState::Done, 1.0)
        } else if any_started {
            (
                BounceItemState::Active,
                (fraction_sum / count).clamp(0.0, 0.9999),
            )
        } else {
            (BounceItemState::Queued, 0.0)
        };
        let (arrangement_fill_fraction, filled_bins, peaks) = match arrangement_progress {
            Some(progress) => (progress.fill_fraction, progress.filled_bins, progress.peaks),
            None => (0.0, 0, [0; BOUNCE_PREVIEW_BINS]),
        };
        BounceTrackProgress {
            state,
            fraction,
            arrangement_span: visual.arrangement_span,
            arrangement_fill_fraction,
            filled_bins,
            peaks,
            clear_only: false,
            cancelling,
        }
    }

    /// Arrangement lane overlay showing pending bounce footprint, live left-to-right
    /// filled bounced clip with rendered waveform peaks, and a compact status badge.
    pub(in crate::editor) fn in_place_bounce_lane_overlay(
        &self,
        track: &Track,
        viewport: Viewport,
        theme: impl theme::ThemeSource,
    ) -> Option<Div> {
        let active_theme = theme.active_theme();
        let track_id = track.id();
        let progress = self.in_place_bounce_track(track_id)?;
        let viewport_end = viewport.end()?;
        if viewport.length == 0 {
            return None;
        }
        let body_height = self.track_body_height(track_id);
        let accent = theme::element_colors(active_theme, track.color()).accent;
        let mut layer = div()
            .absolute()
            .inset_0()
            .debug_selector(move || format!("bounce-track-overlay-{}", track_id.value()));

        if let Some((span_start, span_end)) = progress.arrangement_span
            && span_end > span_start
        {
            let span_len = span_end - span_start;
            let filled_end = if progress.state == BounceItemState::Done {
                span_end
            } else {
                span_start
                    .saturating_add(
                        ((span_len as f64) * f64::from(progress.arrangement_fill_fraction)).round()
                            as u64,
                    )
                    .min(span_end)
            };

            // Pending unfilled footprint over dimmed source clips.
            if filled_end < span_end {
                let pending_start = span_start.max(viewport.start);
                let pending_end = span_end.min(viewport_end);
                if pending_end > pending_start {
                    let left_frac =
                        (pending_start - viewport.start) as f32 / viewport.length as f32;
                    let width_frac = (pending_end - pending_start) as f32 / viewport.length as f32;
                    layer = layer.child(
                        div()
                            .debug_selector(move || {
                                format!("bounce-track-pending-{}", track_id.value())
                            })
                            .absolute()
                            .top_0()
                            .bottom(px(1.0))
                            .left(relative(left_frac))
                            .w(relative(width_frac))
                            .border_1()
                            .border_color(gpui::Hsla::from(rgb(accent)).alpha(0.35))
                            .bg(gpui::Hsla::from(rgb(accent)).alpha(0.05)),
                    );
                }
            }

            // Live filling-in bounced clip with rendered waveform peaks.
            if filled_end > span_start {
                let vis_start = span_start.max(viewport.start);
                let vis_end = filled_end.min(viewport_end);
                if vis_end > vis_start {
                    let left_frac = (vis_start - viewport.start) as f32 / viewport.length as f32;
                    let width_frac = (vis_end - vis_start) as f32 / viewport.length as f32;
                    let header_fill = theme::clip_activity_fill(
                        active_theme,
                        track.color(),
                        ClipFlavor::Accent,
                        false,
                        true,
                    );
                    let body_fill =
                        theme::arrangement_clip_activity_body_fill(header_fill, false, true);
                    let show_header = body_height >= 24.0;
                    let header_h = if show_header {
                        super::clip_name::CLIP_NAME_HEIGHT
                    } else {
                        0.0
                    };
                    let clip_label = if progress.state == BounceItemState::Done {
                        "bounced"
                    } else {
                        "bouncing"
                    };
                    let peaks = progress.peaks;
                    let filled_bins = progress.filled_bins;
                    let waveform_color =
                        rgb(theme::color_in(active_theme, theme::PaletteRole::Waveform));
                    let centerline_color = gpui::Hsla::from(rgb(theme::color_in(
                        active_theme,
                        theme::PaletteRole::Border,
                    )))
                    .alpha(0.5);
                    let waveform_canvas = canvas(
                        |_, _, _| (),
                        move |bounds, _, window, _| {
                            paint_live_bounce_peaks(
                                bounds,
                                LiveBouncePeaks {
                                    span_start,
                                    span_len,
                                    vis_start,
                                    vis_end,
                                    peaks: &peaks,
                                    filled_bins,
                                    waveform_color,
                                    centerline_color,
                                },
                                window,
                            );
                        },
                    )
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(px(header_h))
                    .bottom_0();

                    let mut clip_box = div()
                        .debug_selector(move || format!("bounce-track-filled-{}", track_id.value()))
                        .absolute()
                        .top_0()
                        .bottom(px(1.0))
                        .left(relative(left_frac))
                        .w(relative(width_frac))
                        .overflow_hidden()
                        .bg(rgb(body_fill))
                        .border_1()
                        .border_color(rgb(theme::color_in(
                            active_theme,
                            theme::PaletteRole::ClipOutline,
                        )))
                        .children([waveform_canvas]);

                    if show_header {
                        clip_box = clip_box.child(
                            div()
                                .absolute()
                                .top_0()
                                .left_0()
                                .right_0()
                                .h(px(header_h))
                                .px_1()
                                .flex()
                                .items_center()
                                .overflow_hidden()
                                .bg(rgb(header_fill))
                                .text_color(rgb(theme::color_in(
                                    active_theme,
                                    theme::PaletteRole::ClipText,
                                )))
                                .text_size(px(10.0))
                                .child(theme::text(clip_label)),
                        );
                    }
                    layer = layer.children([clip_box]);
                }

                // Bright leading-edge sweep line while actively rendering across the span.
                if progress.state == BounceItemState::Active
                    && filled_end < span_end
                    && filled_end >= viewport.start
                    && filled_end <= viewport_end
                {
                    let sweep_frac = (filled_end - viewport.start) as f32 / viewport.length as f32;
                    layer = layer.child(
                        div()
                            .debug_selector(move || {
                                format!("bounce-track-sweep-{}", track_id.value())
                            })
                            .absolute()
                            .top_0()
                            .bottom(px(1.0))
                            .left(relative(sweep_frac))
                            .w(px(2.0))
                            .bg(rgb(theme::color_in(
                                active_theme,
                                theme::PaletteRole::Primary,
                            ))),
                    );
                }
            }
        }

        // Compact lowercase badge anchored near the right divider (always visible regardless of horizontal scroll).
        if body_height >= 20.0 {
            let group_rail_inset = self
                .timeline_nav
                .track_hierarchy_indent
                .ancestors(track_id)
                .len() as f32
                * 2.0;
            let text_color = if progress.cancelling || progress.clear_only {
                theme::color_in(active_theme, theme::PaletteRole::Muted)
            } else {
                match progress.state {
                    BounceItemState::Queued => {
                        theme::color_in(active_theme, theme::PaletteRole::Muted)
                    }
                    BounceItemState::Active => {
                        theme::color_in(active_theme, theme::PaletteRole::Primary)
                    }
                    BounceItemState::Done => {
                        theme::color_in(active_theme, theme::PaletteRole::Text)
                    }
                }
            };
            layer = layer.child(
                div()
                    .debug_selector(move || format!("bounce-track-badge-{}", track_id.value()))
                    .absolute()
                    .right(px(8.0 + group_rail_inset))
                    .top(px(3.0))
                    .h(px(14.0))
                    .px(px(5.0))
                    .flex()
                    .items_center()
                    .bg(gpui::Hsla::from(rgb(theme::color_in(
                        active_theme,
                        theme::PaletteRole::Background,
                    )))
                    .alpha(0.9))
                    .border_1()
                    .border_color(rgb(theme::color_in(
                        active_theme,
                        theme::PaletteRole::Border,
                    )))
                    .text_size(px(10.0))
                    .text_color(rgb(text_color))
                    .child(theme::text(progress.badge_label())),
            );
        }

        Some(layer)
    }

    /// Thin 2px progress bar along the bottom edge of a track header during bounce in place.
    pub(in crate::editor) fn in_place_bounce_header_bar(
        &self,
        track: &Track,
        hierarchy_indent: f32,
        theme: impl theme::ThemeSource,
    ) -> Option<Div> {
        let active_theme = theme.active_theme();
        let track_id = track.id();
        let progress = self.in_place_bounce_track(track_id)?;
        let rail_left = hierarchy_indent + super::track_hierarchy_indent::RAIL_WIDTH;
        let fill_color = match progress.state {
            BounceItemState::Done => theme::element_colors(active_theme, track.color()).accent,
            BounceItemState::Active | BounceItemState::Queued => {
                theme::color_in(active_theme, theme::PaletteRole::Primary)
            }
        };
        let fill_fraction = if progress.state == BounceItemState::Done {
            1.0
        } else {
            progress.fraction.clamp(0.0, 1.0)
        };
        Some(
            div()
                .debug_selector(move || format!("bounce-header-progress-{}", track_id.value()))
                .absolute()
                .left(px(rail_left))
                .right_0()
                .bottom_0()
                .h(px(2.0))
                .overflow_hidden()
                .bg(rgb(theme::color_in(
                    active_theme,
                    theme::PaletteRole::Border,
                )))
                .when(fill_fraction > 0.0, |bar| {
                    bar.child(
                        div()
                            .debug_selector(move || {
                                format!("bounce-header-fill-{}", track_id.value())
                            })
                            .w(relative(fill_fraction))
                            .h_full()
                            .bg(rgb(fill_color)),
                    )
                }),
        )
    }
}

struct LiveBouncePeaks<'a> {
    span_start: u64,
    span_len: u64,
    vis_start: u64,
    vis_end: u64,
    peaks: &'a [u8; BOUNCE_PREVIEW_BINS],
    filled_bins: usize,
    waveform_color: gpui::Rgba,
    centerline_color: gpui::Hsla,
}

fn paint_live_bounce_peaks(
    bounds: gpui::Bounds<gpui::Pixels>,
    spec: LiveBouncePeaks<'_>,
    window: &mut gpui::Window,
) {
    let LiveBouncePeaks {
        span_start,
        span_len,
        vis_start,
        vis_end,
        peaks,
        filled_bins,
        waveform_color,
        centerline_color,
    } = spec;
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    if !width.is_finite() || width <= 0.0 || !height.is_finite() || height < 4.0 {
        return;
    }
    let vis_len = vis_end.saturating_sub(vis_start);
    if vis_len == 0 || span_len == 0 {
        return;
    }
    let center_y = f32::from(bounds.origin.y) + height * 0.5;
    window.paint_quad(gpui::fill(
        gpui::Bounds::new(
            gpui::point(bounds.origin.x, px(center_y)),
            gpui::size(bounds.size.width, px(1.0)),
        ),
        centerline_color,
    ));
    let count = filled_bins.min(BOUNCE_PREVIEW_BINS);
    if count == 0 {
        return;
    }
    let half_max = (height * 0.5 - 1.5).max(1.0);
    let origin_x = f32::from(bounds.origin.x);
    let bins = BOUNCE_PREVIEW_BINS as u128;
    let total = u128::from(span_len);
    for (bin, &peak_u8) in peaks[..count].iter().enumerate() {
        let bin_start = span_start + ((bin as u128 * total) / bins) as u64;
        let bin_end = span_start + ((((bin + 1) as u128) * total) / bins) as u64;
        if bin_end <= vis_start || bin_start >= vis_end {
            continue;
        }
        let clamped_start = bin_start.max(vis_start);
        let clamped_end = bin_end.min(vis_end);
        let x0 = origin_x + ((clamped_start - vis_start) as f64 / vis_len as f64) as f32 * width;
        let x1 = origin_x + ((clamped_end - vis_start) as f64 / vis_len as f64) as f32 * width;
        let bar_w = (x1 - x0).max(1.0);
        if peak_u8 == 0 {
            continue;
        }
        let amp = f32::from(peak_u8) / 255.0;
        let half_h = (amp * half_max).max(1.0);
        window.paint_quad(gpui::fill(
            gpui::Bounds::new(
                gpui::point(px(x0), px(center_y - half_h)),
                gpui::size(px(bar_w), px(half_h * 2.0)),
            ),
            waveform_color,
        ));
    }
}
