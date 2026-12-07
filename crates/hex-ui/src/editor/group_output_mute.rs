//! Visual overlays for authored `group_output_mutes` ranges on group lanes and
//! their expanded descendants. Passive display only; owns no hitbox or edits.
use super::{EditorView, ViewState, viewport::Viewport};
use crate::theme;
use gpui::{AnyElement, Hsla, PathBuilder, canvas, div, point, prelude::*, px, relative, rgb};
use hex_project::{GroupOutputMuteRange, MAX_GROUP_DEPTH, Project, Track, TrackId};
use hex_ui_model::section_focus_geometry::{HatchGeometry, segments};

const OWN_VEIL_ALPHA: f32 = 0.56;
const OWN_HATCH_ALPHA: f32 = 0.38;
const OWN_HATCH_SPACING: f32 = 8.0;
const OWN_BORDER_ALPHA: f32 = 0.72;
const OWN_TOP_RULE_PX: f32 = 2.0;
const OWN_BADGE_MIN_PX: f32 = 46.0;
const OWN_BADGE_FALLBACK_FRAC: f32 = 0.05;

const INHERITED_VEIL_ALPHA: f32 = 0.42;
const INHERITED_HATCH_ALPHA: f32 = 0.24;
const INHERITED_HATCH_SPACING: f32 = 10.0;
const INHERITED_BORDER_ALPHA: f32 = 0.48;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct VisibleMuteSpan {
    pub(super) index: usize,
    pub(super) left_frac: f32,
    pub(super) width_frac: f32,
    pub(super) show_left_edge: bool,
    pub(super) show_right_edge: bool,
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

/// Collect the merged `group_output_mutes` inherited from any enclosing ancestor
/// group(s), excluding intervals already owned directly by `track`.
pub(super) fn inherited_group_output_mutes(
    project: &Project,
    track: &Track,
) -> Vec<GroupOutputMuteRange> {
    let mut collected = Vec::new();
    let mut parent = track.parent_group();
    let mut depth = 0;
    while let Some(group_id) = parent
        && depth < MAX_GROUP_DEPTH
    {
        depth += 1;
        let Some(group) = project.track(group_id) else {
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

fn hatch_canvas(hatch_color: Hsla, spacing: f32) -> AnyElement {
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let scale = window.scale_factor();
            if !scale.is_finite() || scale <= 0.0 {
                return;
            }
            let width = f32::from(bounds.size.width);
            let height = f32::from(bounds.size.height);
            if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
                return;
            }
            let visible = bounds.intersect(&window.content_mask().bounds);
            let mut path = PathBuilder::stroke(px(1.0 / scale));
            let count = segments(
                [width, height],
                0.0,
                [
                    f32::from(visible.left() - bounds.left()),
                    f32::from(visible.top() - bounds.top()),
                    f32::from(visible.right() - bounds.left()),
                    f32::from(visible.bottom() - bounds.top()),
                ],
                scale,
                HatchGeometry {
                    angle_degrees: 45.0,
                    spacing,
                    outline_device_px: 1.0,
                },
                |[from, to]| {
                    path.move_to(point(
                        bounds.left() + px(from[0]),
                        bounds.top() + px(from[1]),
                    ));
                    path.line_to(point(bounds.left() + px(to[0]), bounds.top() + px(to[1])));
                },
            );
            if count > 0
                && let Ok(built) = path.build()
            {
                window.paint_path(built, hatch_color);
            }
        },
    )
    .absolute()
    .inset_0()
    .into_any_element()
}

struct MuteSpanStyle {
    veil_alpha: f32,
    hatch_alpha: f32,
    hatch_spacing: f32,
    border_alpha: f32,
    edge_width: f32,
    hairline: f32,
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
    let background = theme::color_in(active_theme, theme::PaletteRole::Background);
    let muted_outline = theme::clip_activity_outline(active_theme, false, theme::PaletteRole::Text);
    let muted_text = theme::color_in(active_theme, theme::PaletteRole::SecondaryText);
    let veil = Hsla::from(rgb(background)).alpha(style.veil_alpha);
    let hatch_color = Hsla::from(rgb(muted_outline)).alpha(style.hatch_alpha);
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
        .when(!inherited, |el| {
            el.border_t(px(OWN_TOP_RULE_PX))
                .border_b(px(style.hairline))
        })
        .when(span.show_left_edge, |el| el.border_l(px(style.edge_width)))
        .when(span.show_right_edge, |el| el.border_r(px(style.edge_width)))
        .child(hatch_canvas(hatch_color, style.hatch_spacing));

    if style.show_badge {
        overlay = overlay.child(
            div()
                .debug_selector(move || {
                    format!("group-output-mute-badge-{}-{index}", track_id.value())
                })
                .absolute()
                .top(px(4.0))
                .left(px(5.0))
                .px(px(4.0))
                .py(px(1.0))
                .rounded(px(2.0))
                .bg(Hsla::from(rgb(background)).alpha(0.88))
                .border_1()
                .border_color(Hsla::from(rgb(muted_outline)).alpha(0.6))
                .text_size(px(9.0))
                .line_height(px(11.0))
                .text_color(rgb(muted_text))
                .child(theme::text("muted")),
        );
    }

    overlay.into_any_element()
}

impl EditorView {
    /// Passive overlays marking authored `group_output_mutes` on the owning
    /// group head lane and subtly across its expanded descendant rows.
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
        let inherited = inherited_group_output_mutes(&state.project, track);
        if own.is_empty() && inherited.is_empty() {
            return Vec::new();
        }
        let track_id = track.id();
        let hairline = 1.0 / scale_factor.max(1.0);
        let own_edge_width = (1.5_f32).max(hairline);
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
                    veil_alpha: INHERITED_VEIL_ALPHA,
                    hatch_alpha: INHERITED_HATCH_ALPHA,
                    hatch_spacing: INHERITED_HATCH_SPACING,
                    border_alpha: INHERITED_BORDER_ALPHA,
                    edge_width: hairline,
                    hairline,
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
                    veil_alpha: OWN_VEIL_ALPHA,
                    hatch_alpha: OWN_HATCH_ALPHA,
                    hatch_spacing: OWN_HATCH_SPACING,
                    border_alpha: OWN_BORDER_ALPHA,
                    edge_width: own_edge_width,
                    hairline,
                    layer_opacity,
                    show_badge,
                    inherited: false,
                },
            ));
        }
        overlays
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
}
