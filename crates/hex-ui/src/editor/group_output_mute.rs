//! Visual overlays for authored `group_output_mutes` ranges on group lanes and
//! their expanded descendants, plus 1/3 top-bar affordances and selection for
//! group head blocks and muted group ranges.
use super::{
    EditorMode, EditorView, ViewState,
    arrangement_map::Interval,
    edit_cursor::{EditCursor, UNRESOLVED_PULSE_COLOR},
    time_selection::{TimeSelection, header_hit_height},
    viewport::Viewport,
};
use crate::theme;
use gpui::{AnyElement, CursorStyle, Hsla, div, prelude::*, px, relative, rgb};
use hex_project::{
    ClipFlavor, ElementColor, GroupOutputMuteRange, MAX_GROUP_DEPTH, Project, Track, TrackId,
};
use std::time::Instant;

const OWN_VEIL_ALPHA: f32 = 0.80;
const OWN_BORDER_ALPHA: f32 = 0.92;
const OWN_BADGE_MIN_PX: f32 = 46.0;
const OWN_BADGE_FALLBACK_FRAC: f32 = 0.05;

const INHERITED_VEIL_ALPHA: f32 = 0.76;
const INHERITED_BORDER_ALPHA: f32 = 0.72;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct VisibleMuteSpan {
    pub(super) index: usize,
    pub(super) left_frac: f32,
    pub(super) width_frac: f32,
    pub(super) show_left_edge: bool,
    pub(super) show_right_edge: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) struct GroupHeadSegment {
    pub(in crate::editor) start: u64,
    pub(in crate::editor) end: u64,
    pub(in crate::editor) muted: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct VisibleGroupHeadSegment {
    pub(super) index: usize,
    pub(super) segment: GroupHeadSegment,
    pub(super) left_frac: f32,
    pub(super) width_frac: f32,
}

/// Partition a group head's overview blocks and authored `group_output_mutes`
/// into canonical sorted, disjoint segments so both active blocks and muted
/// group sections expose consistent 1/3 top bars.
pub(super) fn group_head_segments(
    blocks: &[Interval],
    own_mutes: &[GroupOutputMuteRange],
) -> Vec<GroupHeadSegment> {
    let mut segments = Vec::with_capacity(blocks.len().saturating_add(own_mutes.len()));
    for &mute in own_mutes {
        segments.push(GroupHeadSegment {
            start: mute.start(),
            end: mute.end(),
            muted: true,
        });
    }
    let mut mute_index = 0;
    for &block in blocks {
        if block.start >= block.end {
            continue;
        }
        let mut cursor = block.start;
        while mute_index < own_mutes.len() && own_mutes[mute_index].end() <= cursor {
            mute_index += 1;
        }
        let mut scan = mute_index;
        while scan < own_mutes.len() && own_mutes[scan].start() < block.end {
            let cut = own_mutes[scan];
            if cut.start() > cursor {
                segments.push(GroupHeadSegment {
                    start: cursor,
                    end: cut.start(),
                    muted: false,
                });
            }
            cursor = cursor.max(cut.end());
            if cursor >= block.end {
                break;
            }
            scan += 1;
        }
        if cursor < block.end {
            segments.push(GroupHeadSegment {
                start: cursor,
                end: block.end,
                muted: false,
            });
        }
    }
    segments.sort_unstable_by_key(|segment| (segment.start, segment.end));
    segments
}

pub(super) fn visible_group_head_segments(
    segments: &[GroupHeadSegment],
    viewport: Viewport,
) -> Vec<VisibleGroupHeadSegment> {
    if segments.is_empty() || viewport.length == 0 {
        return Vec::new();
    }
    let Some(viewport_end) = viewport.end() else {
        return Vec::new();
    };
    let first = segments.partition_point(|segment| segment.end <= viewport.start);
    let mut visible = Vec::new();
    for (offset, &segment) in segments[first..].iter().enumerate() {
        if segment.start >= viewport_end {
            break;
        }
        let visible_start = segment.start.max(viewport.start);
        let visible_end = segment.end.min(viewport_end);
        if visible_start >= visible_end {
            continue;
        }
        visible.push(VisibleGroupHeadSegment {
            index: first + offset,
            segment,
            left_frac: (visible_start - viewport.start) as f32 / viewport.length as f32,
            width_frac: (visible_end - visible_start) as f32 / viewport.length as f32,
        });
    }
    visible
}

/// Merge sorted or unsorted group output mute ranges into a canonical sorted,
/// disjoint list (uniting overlapping or adjacent intervals).
fn merge_mute_ranges(mut ranges: Vec<GroupOutputMuteRange>) -> Vec<GroupOutputMuteRange> {
    if ranges.len() <= 1 {
        return ranges;
    }
    ranges.sort_unstable_by_key(|range| (range.start(), range.end()));
    let mut merged: Vec<GroupOutputMuteRange> = Vec::with_capacity(ranges.len());
    for range in ranges {
        if let Some(last) = merged.last_mut()
            && range.start() <= last.end()
        {
            if let Ok(united) = GroupOutputMuteRange::new(last.start(), last.end().max(range.end()))
            {
                *last = united;
            }
            continue;
        }
        merged.push(range);
    }
    merged
}

/// Subtract sorted, disjoint `excluded` intervals from sorted, disjoint `source`
/// intervals so nested groups never double-paint over their own mute overlays.
fn subtract_mute_ranges(
    source: &[GroupOutputMuteRange],
    excluded: &[GroupOutputMuteRange],
) -> Vec<GroupOutputMuteRange> {
    if source.is_empty() || excluded.is_empty() {
        return source.to_vec();
    }
    let mut result = Vec::with_capacity(source.len());
    let mut ex_index = 0;
    for &range in source {
        let mut cursor = range.start();
        while ex_index < excluded.len() && excluded[ex_index].end() <= cursor {
            ex_index += 1;
        }
        let mut scan = ex_index;
        while scan < excluded.len() && excluded[scan].start() < range.end() {
            let cut = excluded[scan];
            if cut.start() > cursor
                && let Ok(piece) = GroupOutputMuteRange::new(cursor, cut.start())
            {
                result.push(piece);
            }
            cursor = cursor.max(cut.end());
            if cursor >= range.end() {
                break;
            }
            scan += 1;
        }
        if cursor < range.end()
            && let Ok(piece) = GroupOutputMuteRange::new(cursor, range.end())
        {
            result.push(piece);
        }
    }
    result
}

/// Per-revision index of group tracks to their slice positions in `Project::tracks()`,
/// populated only when at least one group track has authored `group_output_mutes`.
/// Turns per-row ancestor lookup from `O(T * depth)` linear scans into `O(depth)`
/// (or `O(1)` with zero allocations when no group output mutes exist).
pub(in crate::editor) struct GroupMuteAncestorIndex {
    group_indices: std::collections::HashMap<TrackId, usize>,
}

impl GroupMuteAncestorIndex {
    pub(in crate::editor) fn build(project: &Project) -> Self {
        let tracks = project.tracks();
        if !tracks
            .iter()
            .any(|track| !track.group_output_mutes().is_empty())
        {
            return Self {
                group_indices: std::collections::HashMap::new(),
            };
        }
        let mut group_indices = std::collections::HashMap::new();
        for (index, track) in tracks.iter().enumerate() {
            if track.is_group() {
                group_indices.insert(track.id(), index);
            }
        }
        Self { group_indices }
    }

    pub(in crate::editor) fn has_any_mutes(&self) -> bool {
        !self.group_indices.is_empty()
    }

    pub(super) fn inherited_for(
        &self,
        project: &Project,
        track: &Track,
    ) -> Vec<GroupOutputMuteRange> {
        if self.group_indices.is_empty() || track.parent_group().is_none() {
            return Vec::new();
        }
        let tracks = project.tracks();
        let mut collected = Vec::new();
        let mut parent = track.parent_group();
        let mut depth = 0;
        while let Some(group_id) = parent
            && depth < MAX_GROUP_DEPTH
        {
            depth += 1;
            let Some(&idx) = self.group_indices.get(&group_id) else {
                break;
            };
            let Some(group) = tracks.get(idx) else {
                break;
            };
            collected.extend_from_slice(group.group_output_mutes());
            parent = group.parent_group();
        }
        if collected.is_empty() {
            return collected;
        }
        let merged = merge_mute_ranges(collected);
        subtract_mute_ranges(&merged, track.group_output_mutes())
    }
}

/// Collect the merged `group_output_mutes` inherited from any enclosing ancestor
/// group(s), excluding intervals already owned directly by `track`.
#[cfg(test)]
pub(super) fn inherited_group_output_mutes(
    project: &Project,
    track: &Track,
) -> Vec<GroupOutputMuteRange> {
    GroupMuteAncestorIndex::build(project).inherited_for(project, track)
}

/// Project authored half-open mute ranges onto the current Arrangement viewport.
pub(super) fn visible_group_output_mute_spans(
    ranges: &[GroupOutputMuteRange],
    viewport: Viewport,
) -> Vec<VisibleMuteSpan> {
    if ranges.is_empty() || viewport.length == 0 {
        return Vec::new();
    }
    let Some(viewport_end) = viewport.end() else {
        return Vec::new();
    };
    let first = ranges.partition_point(|range| range.end() <= viewport.start);
    let mut spans = Vec::new();
    for (offset, &range) in ranges[first..].iter().enumerate() {
        if range.start() >= viewport_end {
            break;
        }
        let visible_start = range.start().max(viewport.start);
        let visible_end = range.end().min(viewport_end);
        if visible_start >= visible_end {
            continue;
        }
        spans.push(VisibleMuteSpan {
            index: first + offset,
            left_frac: (visible_start - viewport.start) as f32 / viewport.length as f32,
            width_frac: (visible_end - visible_start) as f32 / viewport.length as f32,
            show_left_edge: range.start() >= viewport.start,
            show_right_edge: range.end() <= viewport_end,
        });
    }
    spans
}

struct MuteSpanStyle {
    track_color: ElementColor,
    veil_alpha: f32,
    border_alpha: f32,
    hairline: f32,
    top_bar_height: f32,
    layer_opacity: f32,
    show_badge: bool,
    inherited: bool,
}

fn build_mute_span_overlay(
    track_id: TrackId,
    span: VisibleMuteSpan,
    theme: impl theme::ThemeSource,
    style: MuteSpanStyle,
) -> AnyElement {
    let active_theme = theme.active_theme();
    let muted_fill = theme::clip_activity_fill(
        active_theme,
        style.track_color,
        ClipFlavor::Muted,
        false,
        false,
    );
    let muted_outline =
        theme::clip_activity_outline(active_theme, false, theme::PaletteRole::ClipOutline);
    let muted_text = theme::readable_text(
        muted_fill,
        theme::color_in(active_theme, theme::PaletteRole::Text),
    );
    let veil = Hsla::from(rgb(muted_fill)).alpha(style.veil_alpha);
    let border_color = Hsla::from(rgb(muted_outline)).alpha(style.border_alpha);
    let index = span.index;
    let inherited = style.inherited;

    let mut overlay = div()
        .debug_selector(move || {
            if inherited {
                format!("inherited-group-output-mute-{}-{index}", track_id.value())
            } else {
                format!("group-output-mute-{}-{index}", track_id.value())
            }
        })
        .absolute()
        .top_0()
        .bottom_0()
        .left(relative(span.left_frac))
        .w(relative(span.width_frac))
        .overflow_hidden()
        .opacity(style.layer_opacity)
        .bg(veil)
        .border_color(border_color)
        .when(!inherited, |el| el.border_t(px(1.0)).border_b(px(1.0)))
        .when(span.show_left_edge, |el| el.border_l(px(style.hairline)))
        .when(span.show_right_edge, |el| el.border_r(px(style.hairline)))
        .when(!inherited && style.top_bar_height > 0.0, |el| {
            el.child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(px(style.top_bar_height))
                    .bg(Hsla::from(rgb(muted_fill)).alpha(0.32))
                    .border_b(px(style.hairline))
                    .border_color(Hsla::from(rgb(muted_text)).alpha(0.28)),
            )
        });

    if style.show_badge {
        overlay = overlay.child(
            div()
                .debug_selector(move || {
                    format!("group-output-mute-badge-{}-{index}", track_id.value())
                })
                .absolute()
                .top_0()
                .left_0()
                .h(px(style.top_bar_height))
                .px(px(5.0))
                .flex()
                .items_center()
                .overflow_hidden()
                .text_size(px(9.0))
                .line_height(px(11.0))
                .text_color(Hsla::from(rgb(muted_text)).alpha(0.82))
                .child(theme::text("muted")),
        );
    }

    overlay.into_any_element()
}

impl EditorView {
    pub(in crate::editor) fn ensure_group_mute_index(&mut self, state: &ViewState) {
        let key = (self.project_generation, state.revision);
        if self
            .timeline_caches
            .group_mute_index
            .as_ref()
            .is_some_and(|(gen_id, rev, _)| (*gen_id, *rev) == key)
        {
            return;
        }
        let index = GroupMuteAncestorIndex::build(&state.project);
        self.timeline_caches.group_mute_index = Some((key.0, key.1, index));
    }

    /// Passive overlays marking authored `group_output_mutes` on the owning
    /// group head lane and across its expanded descendant rows using the shared
    /// muted clip colors.
    pub(in crate::editor) fn group_output_mute_lane_overlays(
        &self,
        state: &ViewState,
        track: &Track,
        viewport: Viewport,
        scale_factor: f32,
        theme: impl theme::ThemeSource,
    ) -> Vec<AnyElement> {
        let active_theme = theme.active_theme();
        let own = track.group_output_mutes();
        let key = (self.project_generation, state.revision);
        let inherited = match self.timeline_caches.group_mute_index.as_ref() {
            Some((gen_id, rev, index)) if (*gen_id, *rev) == key => {
                if !index.has_any_mutes() {
                    if own.is_empty() {
                        return Vec::new();
                    }
                    Vec::new()
                } else {
                    index.inherited_for(&state.project, track)
                }
            }
            _ => GroupMuteAncestorIndex::build(&state.project).inherited_for(&state.project, track),
        };
        if own.is_empty() && inherited.is_empty() {
            return Vec::new();
        }
        let track_id = track.id();
        let track_color = track.color();
        let hairline = 1.0 / scale_factor.max(1.0);
        let top_bar_height = header_hit_height(self.track_body_height(track_id));
        let layer_opacity = if self.tracks.automation_view.enabled {
            0.35
        } else {
            1.0
        };
        let lane_width = self
            .timeline_caches
            .drag_lanes
            .get(&track_id)
            .map_or(0.0, |lane| lane.width);

        let mut overlays = Vec::new();
        for span in visible_group_output_mute_spans(&inherited, viewport) {
            overlays.push(build_mute_span_overlay(
                track_id,
                span,
                active_theme,
                MuteSpanStyle {
                    track_color,
                    veil_alpha: INHERITED_VEIL_ALPHA,
                    border_alpha: INHERITED_BORDER_ALPHA,
                    hairline,
                    top_bar_height,
                    layer_opacity,
                    show_badge: false,
                    inherited: true,
                },
            ));
        }
        for span in visible_group_output_mute_spans(own, viewport) {
            let show_badge = if lane_width > 0.0 {
                span.width_frac * lane_width >= OWN_BADGE_MIN_PX
            } else {
                span.width_frac >= OWN_BADGE_FALLBACK_FRAC
            };
            overlays.push(build_mute_span_overlay(
                track_id,
                span,
                active_theme,
                MuteSpanStyle {
                    track_color,
                    veil_alpha: OWN_VEIL_ALPHA,
                    border_alpha: OWN_BORDER_ALPHA,
                    hairline,
                    top_bar_height,
                    layer_opacity,
                    show_badge,
                    inherited: false,
                },
            ));
        }
        overlays
    }

    /// Interactive 1/3 top bars over active group overview blocks and authored
    /// muted group sections so users can click to select or pick them up and
    /// immediately toggle mute (`/`).
    pub(in crate::editor) fn group_head_top_bar_overlays(
        &self,
        state: &ViewState,
        track: &Track,
        viewport: Viewport,
        scale_factor: f32,
        theme: impl theme::ThemeSource,
    ) -> Vec<AnyElement> {
        if !track.is_group() {
            return Vec::new();
        }
        let track_id = track.id();
        let segments = self.group_head_segments_for(state, track);
        let visible = visible_group_head_segments(&segments, viewport);
        if visible.is_empty() {
            return Vec::new();
        }
        let active_theme = theme.active_theme();
        let top_bar_height = header_hit_height(self.track_body_height(track_id));
        if top_bar_height <= 0.0 {
            return Vec::new();
        }
        let hairline = 1.0 / scale_factor.max(1.0);
        let drag_available = self.range_input_available();
        let layer_opacity = if self.tracks.automation_view.enabled {
            0.35
        } else {
            1.0
        };
        let (section_fill, _, section_border) =
            theme::section_colors(active_theme, track.color(), false, false);
        let (section_hover_fill, _, _) =
            theme::section_colors(active_theme, track.color(), false, true);
        let muted_hover_fill =
            theme::clip_activity_fill(active_theme, track.color(), ClipFlavor::Muted, true, false);

        let mut bars = Vec::with_capacity(visible.len());
        for span in visible {
            let index = span.index;
            let muted = span.segment.muted;
            let id = gpui::ElementId::Name(
                format!("group-head-top-bar-{}-{index}", track_id.value()).into(),
            );
            let hover_bg = if muted {
                Hsla::from(rgb(muted_hover_fill)).alpha(0.36)
            } else {
                Hsla::from(rgb(section_hover_fill)).alpha(0.65)
            };
            bars.push(
                div()
                    .id(id)
                    .debug_selector(move || {
                        format!("group-head-top-bar-{}-{index}", track_id.value())
                    })
                    .absolute()
                    .top_0()
                    .left(relative(span.left_frac))
                    .w(relative(span.width_frac))
                    .h(px(top_bar_height))
                    .opacity(layer_opacity)
                    .when(!muted, |bar| {
                        bar.bg(Hsla::from(rgb(section_fill)).alpha(0.45))
                            .border_b(px(hairline))
                            .border_color(Hsla::from(rgb(section_border)).alpha(0.55))
                    })
                    .cursor(if drag_available {
                        CursorStyle::OpenHand
                    } else {
                        CursorStyle::Arrow
                    })
                    .when(drag_available, move |bar| {
                        bar.hover(move |style| style.bg(hover_bg))
                    })
                    .into_any_element(),
            );
        }
        bars
    }

    pub(in crate::editor) fn group_head_segments_for(
        &self,
        state: &ViewState,
        track: &Track,
    ) -> Vec<GroupHeadSegment> {
        if !track.is_group() {
            return Vec::new();
        }
        let overview = self.timeline_caches.group_overview_cache.borrow_mut().read(
            self.project_generation,
            state.revision,
            &state.project,
        );
        let blocks = overview
            .get(&track.id())
            .map_or(&[][..], |group| group.blocks.as_slice());
        group_head_segments(blocks, track.group_output_mutes())
    }

    /// Hit-test a group head block or muted group range at window coordinates `(x, y)`.
    /// When `top_bar_only` is true, only hits inside the 1/3 top bar match.
    pub(in crate::editor) fn group_head_segment_at(
        &self,
        x: f32,
        y: f32,
        top_bar_only: bool,
    ) -> Option<(TrackId, GroupHeadSegment)> {
        if self.mode != EditorMode::Arrangement {
            return None;
        }
        let state = self.state.as_ref()?;
        let (track_id, lane) = self.visible_lane_at(x, y)?;
        let track = state.project.track(track_id)?;
        if !track.is_group() {
            return None;
        }
        if top_bar_only && y >= lane.top + header_hit_height(lane.height) {
            return None;
        }
        let viewport = self.visible_viewport(state.timeline_frames);
        let frame = super::seek::pointer_to_frame(x, lane.left, lane.width, viewport)?;
        let segments = self.group_head_segments_for(state, track);
        let index = segments.partition_point(|segment| segment.end <= frame);
        let segment = segments.get(index).copied()?;
        (segment.start <= frame && frame < segment.end).then_some((track_id, segment))
    }

    /// Select a group head segment's exact `[start, end)` time range on its
    /// owning group track so `/` immediately unmutes or mutes it.
    pub(in crate::editor) fn select_group_head_segment(
        &mut self,
        track_id: TrackId,
        segment: GroupHeadSegment,
        extend: bool,
    ) -> bool {
        if !self.range_input_available() || segment.start >= segment.end {
            return false;
        }
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        if !state.project.track(track_id).is_some_and(Track::is_group) {
            return false;
        }
        let (anchor_track, end_track, anchor_frame, end_frame) = if extend {
            if let Some(existing) = self.interaction.time_selection {
                let current_start = existing.anchor_frame.min(existing.end_frame);
                let current_end = existing.anchor_frame.max(existing.end_frame);
                (
                    existing.anchor_track.unwrap_or(track_id),
                    track_id,
                    current_start.min(segment.start),
                    current_end.max(segment.end),
                )
            } else if let Some(cursor) = self
                .interaction
                .edit_cursor
                .filter(|cursor| cursor.generation == self.project_generation)
            {
                (
                    cursor.track.unwrap_or(track_id),
                    track_id,
                    cursor.frame.min(segment.start),
                    cursor.frame.max(segment.end),
                )
            } else {
                (track_id, track_id, segment.start, segment.end)
            }
        } else {
            (track_id, track_id, segment.start, segment.end)
        };
        self.clear_automation_range();
        self.retire_section_pointer_context_for_range();
        self.advance_selection_intent();
        self.interaction.time_selection_project_scope = false;
        self.interaction.time_selection = Some(TimeSelection {
            anchor_track: Some(anchor_track),
            end_track: Some(end_track),
            anchor_frame,
            end_frame,
        });
        self.interaction.edit_cursor = Some(EditCursor {
            track: Some(track_id),
            frame: anchor_frame.min(end_frame),
            generation: self.project_generation,
            pulse_color: UNRESOLVED_PULSE_COLOR,
            pulse_started: Instant::now(),
        });
        self.select_lane_span(anchor_track, end_track);
        self.selected_clip = None;
        self.cancel_midi_note_gesture();
        self.interaction.suppress_cursor_click = true;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_project::{Command, Created, Editor, TrackSelectionIds};

    fn group_fixture() -> (Project, TrackId, TrackId, TrackId) {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(child) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "child".into(),
            }))
            .unwrap()
        else {
            panic!("child");
        };
        let Created::Track(inner) = editor
            .execute(Command::from(hex_project::TrackCommand::GroupTracks {
                tracks: TrackSelectionIds::new(&[child]).unwrap(),
                name: "inner".into(),
            }))
            .unwrap()
        else {
            panic!("inner");
        };
        let Created::Track(outer) = editor
            .execute(Command::from(hex_project::TrackCommand::GroupTracks {
                tracks: TrackSelectionIds::new(&[inner]).unwrap(),
                name: "outer".into(),
            }))
            .unwrap()
        else {
            panic!("outer");
        };
        (editor.project().clone(), outer, inner, child)
    }

    #[test]
    fn inherited_mutes_merge_nested_ancestors_and_exclude_own_ranges() {
        let (mut project, outer, inner, child) = group_fixture();
        project
            .add_group_output_mute(outer, GroupOutputMuteRange::new(100, 300).unwrap())
            .unwrap();
        project
            .add_group_output_mute(inner, GroupOutputMuteRange::new(200, 400).unwrap())
            .unwrap();

        assert!(inherited_group_output_mutes(&project, project.track(outer).unwrap()).is_empty());
        assert_eq!(
            inherited_group_output_mutes(&project, project.track(inner).unwrap()),
            vec![GroupOutputMuteRange::new(100, 200).unwrap()]
        );
        assert_eq!(
            inherited_group_output_mutes(&project, project.track(child).unwrap()),
            vec![GroupOutputMuteRange::new(100, 400).unwrap()]
        );
    }

    #[test]
    fn visible_mute_spans_clip_to_viewport_and_track_edges() {
        let ranges = [
            GroupOutputMuteRange::new(0, 100).unwrap(),
            GroupOutputMuteRange::new(150, 350).unwrap(),
            GroupOutputMuteRange::new(400, 600).unwrap(),
            GroupOutputMuteRange::new(800, 900).unwrap(),
        ];
        let viewport = Viewport {
            start: 200,
            length: 400,
        };
        let spans = visible_group_output_mute_spans(&ranges, viewport);
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].index, 1);
        assert!((spans[0].left_frac - 0.0).abs() < 1e-6);
        assert!((spans[0].width_frac - 0.375).abs() < 1e-6);
        assert!(!spans[0].show_left_edge);
        assert!(spans[0].show_right_edge);

        assert_eq!(spans[1].index, 2);
        assert!((spans[1].left_frac - 0.5).abs() < 1e-6);
        assert!((spans[1].width_frac - 0.5).abs() < 1e-6);
        assert!(spans[1].show_left_edge);
        assert!(spans[1].show_right_edge);

        assert!(
            visible_group_output_mute_spans(
                &ranges,
                Viewport {
                    start: 0,
                    length: 0
                }
            )
            .is_empty()
        );
    }

    #[test]
    fn group_head_segments_partition_active_blocks_and_authored_mutes() {
        let blocks = [
            Interval { start: 0, end: 400 },
            Interval {
                start: 500,
                end: 700,
            },
        ];
        let mutes = [
            GroupOutputMuteRange::new(100, 250).unwrap(),
            GroupOutputMuteRange::new(800, 950).unwrap(),
        ];
        let segments = group_head_segments(&blocks, &mutes);
        assert_eq!(
            segments,
            vec![
                GroupHeadSegment {
                    start: 0,
                    end: 100,
                    muted: false,
                },
                GroupHeadSegment {
                    start: 100,
                    end: 250,
                    muted: true,
                },
                GroupHeadSegment {
                    start: 250,
                    end: 400,
                    muted: false,
                },
                GroupHeadSegment {
                    start: 500,
                    end: 700,
                    muted: false,
                },
                GroupHeadSegment {
                    start: 800,
                    end: 950,
                    muted: true,
                },
            ]
        );
        let visible = visible_group_head_segments(
            &segments,
            Viewport {
                start: 200,
                length: 400,
            },
        );
        assert_eq!(visible.len(), 3);
        assert_eq!(visible[0].index, 1);
        assert!(visible[0].segment.muted);
        assert!((visible[0].left_frac - 0.0).abs() < 1e-6);
        assert!((visible[0].width_frac - 0.125).abs() < 1e-6);
        assert_eq!(visible[1].index, 2);
        assert!(!visible[1].segment.muted);
        assert_eq!(visible[2].index, 3);
        assert!(!visible[2].segment.muted);
        assert!(
            visible_group_head_segments(
                &segments,
                Viewport {
                    start: 0,
                    length: 0
                }
            )
            .is_empty()
        );
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod ui_tests {
    use super::*;
    use crate::editor::track_reorder_ui_test::{live_tracks, receive};
    use gpui::{Modifiers, MouseButton, TestAppContext, point};
    use hex_project::{BeatTime, Command, TrackSelectionIds};
    use hex_session::service::Request;

    #[gpui::test]
    fn group_head_top_bars_select_and_toggle_mute_on_active_and_muted_segments(
        cx: &mut TestAppContext,
    ) {
        let (mut visual, view, ids) = live_tracks(cx, 2, false);
        view.update(&mut visual, |v, _| {
            assert!(v.enqueue(Request::Edit(Command::from(
                hex_project::MidiCommand::PlaceMidiClip {
                    track: ids[0],
                    start: BeatTime::ZERO,
                    length: BeatTime::from_quarters(8).unwrap(),
                }
            ))));
        });
        receive(&mut visual, &view);
        view.update(&mut visual, |v, _| {
            assert!(v.enqueue(Request::Edit(Command::from(
                hex_project::TrackCommand::GroupTracks {
                    tracks: TrackSelectionIds::new(&ids).unwrap(),
                    name: "drums".into(),
                }
            ))));
        });
        receive(&mut visual, &view);
        let group = view.update(&mut visual, |v, cx| {
            let group = v.state.as_ref().unwrap().project.tracks()[0].id();
            v.viewport = Some(Viewport {
                start: 0,
                length: 384_000,
            });
            cx.notify();
            group
        });
        visual.run_until_parked();

        let lane_sel = Box::leak(format!("arrangement-lane-{}", group.value()).into_boxed_str())
            as &'static str;
        let top_bar_0 =
            Box::leak(format!("group-head-top-bar-{}-0", group.value()).into_boxed_str())
                as &'static str;
        let top_bar_1 =
            Box::leak(format!("group-head-top-bar-{}-1", group.value()).into_boxed_str())
                as &'static str;
        let top_bar_2 =
            Box::leak(format!("group-head-top-bar-{}-2", group.value()).into_boxed_str())
                as &'static str;
        let mute_0 = Box::leak(format!("group-output-mute-{}-0", group.value()).into_boxed_str())
            as &'static str;

        let lane = visual.debug_bounds(lane_sel).unwrap();
        let bar = visual
            .debug_bounds(top_bar_0)
            .expect("active group overview block must expose a 1/3 top bar");
        let expected_top_bar_h = header_hit_height(f32::from(lane.size.height));
        assert!(
            (f32::from(bar.size.height) - expected_top_bar_h).abs() < 0.5,
            "top bar height must match 1/3 header_hit_height"
        );

        // Single-clicking the active group block's 1/3 top bar selects the exact block.
        visual.simulate_click(bar.center(), Modifiers::default());
        visual.run_until_parked();
        let selected = view.read_with(&visual, |v, _| v.normalized_time_selection().unwrap());
        assert_eq!(selected.tracks(), &[group]);
        assert_eq!((selected.start(), selected.end()), (0, 192_000));

        // Pressing `/` immediately mutes that exact group range.
        visual.simulate_keystrokes("/");
        receive(&mut visual, &view);
        let group_color = view.read_with(&visual, |v, _| {
            let track = v.state.as_ref().unwrap().project.track(group).unwrap();
            assert_eq!(
                track.group_output_mutes(),
                &[GroupOutputMuteRange::new(0, 192_000).unwrap()]
            );
            track.color()
        });
        let fill = theme::clip_activity_fill(&visual, group_color, ClipFlavor::Muted, false, false);
        // The time selection paints above the mute with identical bounds.
        let expected = Hsla::from(rgb(fill)).alpha(OWN_VEIL_ALPHA).into();
        let scale = visual.update(|window, _| window.scale_factor());
        let bounds = visual.debug_bounds(mute_0).unwrap().scale(scale);
        assert!(
            visual
                .rendered_filled_quads(mute_0)
                .contains(&(bounds, expected))
        );

        // Clicking empty space in the lower 2/3 clears the time selection.
        let lower_empty = point(
            lane.origin.x + lane.size.width * 0.75,
            lane.origin.y + lane.size.height * 0.75,
        );
        visual.simulate_click(lower_empty, Modifiers::default());
        visual.run_until_parked();
        assert!(view.read_with(&visual, |v, _| v.normalized_time_selection().is_none()));

        // Clicking the 1/3 top bar of the muted group range re-selects it so `/` unmutes it.
        let muted_bar = visual
            .debug_bounds(top_bar_0)
            .expect("muted group range must expose a 1/3 top bar");
        visual.simulate_click(muted_bar.center(), Modifiers::default());
        visual.run_until_parked();
        let reselected = view.read_with(&visual, |v, _| v.normalized_time_selection().unwrap());
        assert_eq!(reselected.tracks(), &[group]);
        assert_eq!((reselected.start(), reselected.end()), (0, 192_000));

        visual.simulate_keystrokes("/");
        receive(&mut visual, &view);
        view.read_with(&visual, |v, _| {
            assert!(
                v.state
                    .as_ref()
                    .unwrap()
                    .project
                    .track(group)
                    .unwrap()
                    .group_output_mutes()
                    .is_empty()
            );
        });
        assert!(visual.debug_bounds(mute_0).is_none());

        // Dragging in the lower 2/3 still creates a partial freehand time selection,
        // and muting that slice partitions the group head into 3 selectable top bars.
        let from = point(
            lane.origin.x + lane.size.width * 0.125,
            lane.origin.y + lane.size.height * 0.75,
        );
        let to = point(
            lane.origin.x + lane.size.width * 0.25,
            lane.origin.y + lane.size.height * 0.75,
        );
        visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        visual.simulate_keystrokes("/");
        receive(&mut visual, &view);

        assert!(visual.debug_bounds(top_bar_0).is_some());
        let middle_muted_bar = visual
            .debug_bounds(top_bar_1)
            .expect("partial mute must expose its own middle 1/3 top bar");
        assert!(visual.debug_bounds(top_bar_2).is_some());

        // Clear selection, then click the middle muted top bar to select and unmute just that slice.
        visual.simulate_click(lower_empty, Modifiers::default());
        visual.run_until_parked();
        visual.simulate_click(middle_muted_bar.center(), Modifiers::default());
        visual.run_until_parked();
        let middle_range = view.read_with(&visual, |v, _| v.normalized_time_selection().unwrap());
        assert_eq!(middle_range.tracks(), &[group]);
        assert!(middle_range.start() > 0 && middle_range.end() < 192_000);
        visual.simulate_keystrokes("/");
        receive(&mut visual, &view);
        view.read_with(&visual, |v, _| {
            assert!(
                v.state
                    .as_ref()
                    .unwrap()
                    .project
                    .track(group)
                    .unwrap()
                    .group_output_mutes()
                    .is_empty()
            );
        });
    }
}
