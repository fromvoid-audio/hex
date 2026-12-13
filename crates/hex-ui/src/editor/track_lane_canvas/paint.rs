//! Batched resting-clip lane painting for `TrackLaneCanvas`.
use super::paint_passes::{ClipContentsPassArgs, TitlesAndSelectionPassArgs};
use super::*;

impl TrackLaneCanvas {
    pub(super) fn paint_lane(&self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        let visible = bounds.intersect(&window.content_mask().bounds);
        if visible.is_empty() || self.viewport.length == 0 {
            return;
        }
        let Some(viewport_end) = self.viewport.end() else {
            return;
        };
        let lane_width = f32::from(bounds.size.width);
        let lane_height = f32::from(bounds.size.height);
        if !lane_width.is_finite()
            || lane_width <= 0.0
            || !lane_height.is_finite()
            || lane_height <= 0.0
        {
            return;
        }
        let scale = window.scale_factor().max(1.0);
        let stroke = 1.0 / scale;
        let active_theme = theme::ActiveTheme::get(cx);

        let view = self.editor.read(cx);
        let snapshot_matches = view
            .state
            .as_ref()
            .is_some_and(|s| Arc::ptr_eq(s, &self.snapshot))
            || (self.is_committed_edit_view
                && view
                    .arrangement_duplicate_view()
                    .or_else(|| view.committed_section_copy_view())
                    .or_else(|| view.arrangement_paste_view())
                    .or_else(|| view.time_range_copy_view())
                    .is_some_and(|s| Arc::ptr_eq(s, &self.snapshot)));
        if !snapshot_matches {
            return;
        }
        view.timeline_caches
            .arrangement_clip_index
            .borrow_mut()
            .ensure_current(view.project_generation, &self.snapshot);
        let Some(track) = self
            .snapshot
            .project
            .tracks()
            .get(self.track_index)
            .filter(|t| t.id() == self.track_id)
        else {
            return;
        };

        let index_ref = view.timeline_caches.arrangement_clip_index.borrow();
        let Some(track_index_data) = index_ref.track(self.track_id) else {
            return;
        };
        let track_color = track.color();
        let track_height = view.track_height(self.track_id);
        let track_body_height = view.track_body_height(self.track_id);
        let hover = view
            .interaction
            .hovered_arrangement_clip
            .filter(|h| h.generation == view.project_generation);
        let hovered_alias = hover
            .filter(|h| h.over_alias)
            .and_then(|h| self.snapshot.project.clip_alias(h.clip));
        let hovered_clip = hover.filter(|h| h.track == self.track_id).map(|h| h.clip);
        #[cfg(feature = "ui-test-support")]
        let drag_available = view.drag_available();
        #[cfg(feature = "ui-test-support")]
        let trim_admitted = trim::drag_admitted(view);
        #[cfg(feature = "ui-test-support")]
        let header_hit_height = super::super::time_selection::header_hit_height(lane_height);
        #[cfg(feature = "ui-test-support")]
        let edge_trim_h = trim::edge_trim_height(lane_height);
        #[cfg(feature = "ui-test-support")]
        let fade_key_held = view.interaction.fade_key_held;
        #[cfg(feature = "ui-test-support")]
        let time_selection_key_held = view.interaction.time_selection_key_held;
        let rem_size = f32::from(window.rem_size());
        let font_size = px(rem_size * 0.75);
        let line_height = px(super::super::clip_name::CLIP_NAME_HEIGHT);

        let frames_per_dev_px =
            self.viewport.length as f64 / (f64::from(lane_width) * f64::from(scale));
        let mut narrow_spans: Vec<(f64, f64, NarrowInk)> = Vec::new();
        let mut narrow_fades: Vec<(usize, Bounds<Pixels>, u64, u64, bool)> = Vec::new();
        let mut wide_clips: Vec<WideClipPlan> = Vec::new();

        let is_excluded = |id: ClipId| self.excluded.contains(&id);

        // Ultra-dense LOD fast path: when an entire bin fits inside a sub-pixel
        // column and this track contains no selected/hovered/excluded/focus-filtered
        // clips, emit one narrow span for the whole bin in O(1). Scoping selection
        // per track keeps LOD active across all unselected tracks.
        let track_has_selected_clip = view.track_has_selected_clip(track);
        let use_lod = !view.timeline_nav.arrangement_focus.projection.enabled
            && self.excluded.is_empty()
            && !track_has_selected_clip
            && hovered_clip.is_none()
            && hovered_alias.is_none();

        if use_lod && let Some(lod_bins) = track_index_data.lod_level_for_pixel(frames_per_dev_px) {
            for bin in TrackClipIndex::candidate_bins(lod_bins, self.viewport.start, viewport_end) {
                if bin.end <= self.viewport.start || bin.start >= viewport_end {
                    continue;
                }
                let vis_start = bin.start.max(self.viewport.start);
                let vis_end = bin.end.min(viewport_end);
                if vis_start >= vis_end {
                    continue;
                }
                let left_frac =
                    (vis_start - self.viewport.start) as f64 / self.viewport.length as f64;
                let right_frac =
                    (vis_end - self.viewport.start) as f64 / self.viewport.length as f64;
                let rep = track_index_data.clips.get(bin.representative as usize);
                let (flavor, active) = rep
                    .map(|c| clip_flavor_active(view, track, *c))
                    .unwrap_or((hex_project::ClipFlavor::Muted, true));
                let header_fill =
                    theme::clip_activity_fill(active_theme, track_color, flavor, false, active);
                let fill_color =
                    theme::arrangement_clip_activity_body_fill(header_fill, false, active);
                narrow_spans.push((
                    left_frac,
                    right_frac,
                    NarrowInk {
                        color: fill_color,
                        selected: false,
                    },
                ));
            }
        } else {
            let candidates = track_index_data.candidate_slice(self.viewport.start, viewport_end);
            for &entry in candidates {
                if entry.end <= self.viewport.start || entry.start >= viewport_end {
                    continue;
                }
                if is_excluded(entry.id)
                    || (!self.is_committed_edit_view && !view.arrangement_clip_visible(entry.id))
                {
                    continue;
                }
                let vis_start = entry.start.max(self.viewport.start);
                let vis_end = entry.end.min(viewport_end);
                if vis_start >= vis_end {
                    continue;
                }
                let left_frac =
                    (vis_start - self.viewport.start) as f64 / self.viewport.length as f64;
                let right_frac =
                    (vis_end - self.viewport.start) as f64 / self.viewport.length as f64;
                let width_frac = (vis_end - vis_start) as f64 / self.viewport.length as f64;
                let pixel_width = trim::rendered_clip_width(lane_width, width_frac);
                let selected = view.clip_is_selected(entry.id);
                let (flavor, active, is_midi, idx, looping) = match entry.kind {
                    IndexedClipKind::Audio(i) => {
                        let Some(clip) = track.clips().get(i) else {
                            continue;
                        };
                        let active = view.displayed_clip_active(clip.id(), clip.active());
                        (
                            clip.flavor(),
                            active,
                            false,
                            i,
                            loop_handles::audio_repeats(clip),
                        )
                    }
                    IndexedClipKind::Midi(i) => {
                        let Some(clip) = track.midi_clips().get(i) else {
                            continue;
                        };
                        let active = view.displayed_clip_active(clip.id(), clip.active());
                        (clip.flavor(), active, true, i, clip.looping())
                    }
                };
                let header_fill =
                    theme::clip_activity_fill(active_theme, track_color, flavor, false, active);
                let body_fill =
                    theme::arrangement_clip_activity_body_fill(header_fill, selected, active);
                let narrow = narrow_clips::is_narrow(pixel_width, scale);
                let lane_left_f64 = f64::from(bounds.left());
                let raw_left = lane_left_f64 + left_frac * f64::from(lane_width);
                let raw_right = lane_left_f64 + right_frac * f64::from(lane_width);
                // Match Taffy's physical-pixel rounding so resting canvas clips
                // and promoted overlay clips share identical endpoints at every scale.
                let snapped_left = snap_px(raw_left, scale);
                let snapped_right = snap_px(raw_right, scale);
                let clip_bounds = Bounds::new(
                    point(px(snapped_left), bounds.top()),
                    size(
                        px((snapped_right - snapped_left).max(0.0)),
                        bounds.size.height,
                    ),
                );
                let resolved_width = f32::from(clip_bounds.size.width);

                if narrow {
                    let linked = hovered_alias.is_some_and(|alias| {
                        self.snapshot.project.clip_alias(entry.id) == Some(alias)
                    });
                    narrow_spans.push((
                        left_frac,
                        right_frac,
                        NarrowInk {
                            color: if linked {
                                theme::color_in(active_theme, theme::PaletteRole::Primary)
                            } else {
                                body_fill
                            },
                            selected: selected || linked,
                        },
                    ));
                    if !is_midi
                        && track_height > super::super::track_layout::HEADER_ONLY_HEIGHT
                        && let Some(audio_clip) = track.clips().get(idx)
                    {
                        let fade = view
                            .fade_preview(audio_clip.id())
                            .unwrap_or(audio_clip.retained_fade());
                        if !fade.is_neutral() {
                            narrow_fades.push((idx, clip_bounds, vis_start, vis_end, active));
                        }
                    }
                    #[cfg(feature = "ui-test-support")]
                    {
                        record_narrow_clip_debug_bounds(
                            window,
                            entry.id,
                            is_midi,
                            clip_bounds,
                            #[cfg(feature = "ui-test-support")]
                            header_hit_height,
                            #[cfg(feature = "ui-test-support")]
                            drag_available,
                        );
                    }
                    continue;
                }

                let border = hex_widgets::rectangle_border_width(resolved_width) > 0.0;
                let notched = border && vis_end == entry.end;
                let outline = theme::clip_activity_outline(
                    active_theme,
                    active,
                    if selected {
                        theme::PaletteRole::Primary
                    } else {
                        theme::PaletteRole::ClipOutline
                    },
                );
                let hover_outline = if is_midi {
                    outline
                } else {
                    theme::clip_activity_outline(
                        active_theme,
                        active,
                        if selected {
                            theme::PaletteRole::Primary
                        } else {
                            theme::PaletteRole::Text
                        },
                    )
                };
                let waveform_ink = if is_midi {
                    0
                } else {
                    theme::clip_waveform_ink(
                        active_theme,
                        track_color,
                        theme::ClipWaveformBackground::Arrangement { flavor, selected },
                        active,
                    )
                };
                let shows_detail = if is_midi {
                    track_body_height > super::super::track_layout::HEADER_ONLY_HEIGHT
                } else {
                    track_height > super::super::track_layout::HEADER_ONLY_HEIGHT
                };
                let alias = self.snapshot.project.clip_alias(entry.id);
                wide_clips.push(WideClipPlan {
                    has_alias: alias.is_some(),
                    linked: alias.is_some() && alias == hovered_alias,
                    id: entry.id,
                    is_midi,
                    index: idx,
                    #[cfg(feature = "ui-test-support")]
                    clip_start: entry.start,
                    #[cfg(feature = "ui-test-support")]
                    clip_end: entry.end,
                    visible_start: vis_start,
                    visible_end: vis_end,
                    bounds: clip_bounds,
                    pixel_width: resolved_width,
                    header_fill,
                    body_fill,
                    outline,
                    hover_outline,
                    waveform_ink,
                    selected,
                    hovered: hovered_clip == Some(entry.id),
                    active,
                    border,
                    notched,
                    shows_detail,
                    looping,
                });
            }
        }

        // Record narrow-clip-bars debug selector when narrow bars exist.
        #[cfg(feature = "ui-test-support")]
        if !narrow_spans.is_empty() {
            window.record_debug_bounds(
                format!("narrow-clip-bars-{}", self.track_id.value()),
                bounds,
            );
        }

        // PASS 1: Narrow bars + Wide clip backdrops (fills, headers, borders,
        // notches, header gradients) + unselected trailing edges in ONE paint_layer.
        with_lane_layer(bounds, window, |window| {
            paint_narrow_columns(&narrow_spans, bounds, window);
            for clip in &wide_clips {
                let outline_color = Hsla::from(rgb(if clip.hovered {
                    clip.hover_outline
                } else {
                    clip.outline
                }));
                if clip.border {
                    let cut = if clip.notched {
                        clip_boundary::corner_extent(clip.pixel_width, lane_height)
                    } else {
                        0.0
                    };
                    let header_gradient = if clip.is_midi {
                        track.midi_clips().get(clip.index).and_then(|midi_clip| {
                            if let Some(values) =
                                view.midi_header_loop_values(midi_clip.id(), self.snapshot.revision)
                            {
                                super::super::clip_header_loop::midi_source(
                                    midi_clip,
                                    values,
                                    self.snapshot.project.tempo_map(),
                                    clip.visible_start..clip.visible_end,
                                    clip.pixel_width * scale,
                                )
                            } else if clip.looping {
                                super::super::clip_header_loop::midi(
                                    midi_clip,
                                    None,
                                    self.snapshot.project.tempo_map(),
                                    clip.visible_start..clip.visible_end,
                                    clip.pixel_width * scale,
                                )
                            } else {
                                None
                            }
                        })
                    } else if clip.looping {
                        track.clips().get(clip.index).and_then(|audio_clip| {
                            super::super::clip_header_loop::audio(
                                audio_clip,
                                self.snapshot.project.tempo_map(),
                                clip.visible_start..clip.visible_end,
                                clip.pixel_width * scale,
                            )
                        })
                    } else {
                        None
                    };
                    clip_boundary::paint_backdrop_with_cut(
                        clip.bounds,
                        clip_boundary::BackdropCutPaint {
                            body: clip.body_fill,
                            header_color: clip.header_fill,
                            stroke,
                            header_height: super::super::clip_name::CLIP_NAME_HEIGHT,
                            header_gradient: header_gradient.as_ref(),
                            cut,
                            color: outline_color,
                            muted_hatch: !clip.active,
                        },
                        window,
                        active_theme,
                    );
                    // Header bottom divider line (matches clip_name_surface border_b_1).
                    let text_rgb = theme::readable_text(
                        clip.header_fill,
                        theme::color_in(active_theme, theme::PaletteRole::Text),
                    );
                    let header_h =
                        px(super::super::clip_name::CLIP_NAME_HEIGHT).min(clip.bounds.size.height);
                    let header_bounds = Bounds::from_corners(
                        point(clip.bounds.left() + px(stroke - 1.0), clip.bounds.top()),
                        point(clip.bounds.right() + px(1.0), clip.bounds.top() + header_h),
                    );
                    let inner_mask = Bounds::from_corners(
                        point(clip.bounds.left() + px(stroke), clip.bounds.top() + px(1.0)),
                        point(clip.bounds.right(), clip.bounds.bottom() - px(1.0)),
                    );
                    window.with_content_mask(Some(ContentMask { bounds: inner_mask }), |window| {
                        window.paint_quad(quad(
                            header_bounds,
                            Corners::default(),
                            gpui::transparent_black(),
                            Edges {
                                top: px(0.0),
                                right: px(0.0),
                                bottom: px(1.0),
                                left: px(0.0),
                            },
                            rgba((text_rgb << 8) | 0x70),
                            Default::default(),
                        ));
                    });
                    if !clip.selected {
                        clip_boundary::paint_trailing_with_cut(
                            clip.bounds,
                            stroke,
                            clip.notched.then_some(cut),
                            outline_color,
                            window,
                        );
                    }
                } else {
                    // Sub-border wide clip (> 4 device px, <= rectangle border threshold):
                    // solid body + header + leading/trailing physical hairlines.
                    window.paint_quad(fill(clip.bounds, rgb(clip.body_fill)));
                    let header_rect = Bounds::new(
                        clip.bounds.origin,
                        size(
                            clip.bounds.size.width,
                            px(super::super::clip_name::CLIP_NAME_HEIGHT)
                                .min(clip.bounds.size.height),
                        ),
                    );
                    window.paint_quad(fill(header_rect, rgb(clip.header_fill)));
                    if !clip.active {
                        clip_boundary::paint_muted_hatch(
                            clip.bounds,
                            0.0,
                            active_theme,
                            false,
                            window,
                        );
                    }
                    let leading = Bounds::new(
                        clip.bounds.origin,
                        size(px(stroke), clip.bounds.size.height),
                    );
                    window.paint_quad(fill(leading, outline_color));
                    if !clip.selected {
                        let trailing = Bounds::new(
                            point(clip.bounds.right(), clip.bounds.top()),
                            size(px(stroke), clip.bounds.size.height),
                        );
                        window.paint_quad(fill(trailing, outline_color));
                    }
                }
            }
        });

        // PASS 2: Clip-internal grid lines & loop repeat markers (single paint_layer).
        let any_detail_or_loop = wide_clips.iter().any(|c| c.shows_detail || c.looping);
        if any_detail_or_loop {
            with_lane_layer(bounds, window, |window| {
                let grid_color =
                    Hsla::from(rgb(theme::color_in(active_theme, theme::PaletteRole::Grid)));
                let meter_color = Hsla::from(rgb(theme::color_in(
                    active_theme,
                    theme::PaletteRole::Primary,
                )));
                for clip in &wide_clips {
                    let detail_opacity = theme::clip_detail_opacity(clip.active);
                    if clip.shows_detail {
                        let body_top =
                            clip.bounds.top() + px(super::super::clip_name::CLIP_NAME_HEIGHT);
                        let body_h = (clip.bounds.bottom() - body_top).max(px(0.0));
                        let span = clip.visible_end.saturating_sub(clip.visible_start);
                        if body_h > px(0.0) && span > 0 {
                            let first_line =
                                self.grid.partition_point(|l| l.frame <= clip.visible_start);
                            #[cfg(feature = "ui-test-support")]
                            let mut any_line = false;
                            for line in &self.grid[first_line..] {
                                if line.frame >= clip.visible_end {
                                    break;
                                }
                                #[cfg(feature = "ui-test-support")]
                                {
                                    any_line = true;
                                }
                                // Compute X directly in lane coordinates rounded to
                                // integer logical pixels so clip grid lines share the
                                // exact physical column as the lane's background grid.
                                let lane_frac = (line.frame.saturating_sub(self.viewport.start))
                                    as f64
                                    / self.viewport.length as f64;
                                let x = px(snap_px(
                                    f64::from(bounds.left()) + lane_frac * f64::from(lane_width),
                                    scale,
                                ));
                                let bar_stroke = if scale.max(1.0) >= 2.0 {
                                    2.0 / scale.max(1.0)
                                } else {
                                    stroke
                                };
                                let line_width = if line.meter_marker || line.bar_start {
                                    bar_stroke
                                } else {
                                    stroke
                                };
                                let rect =
                                    Bounds::new(point(x, body_top), size(px(line_width), body_h));
                                let alpha = if line.meter_marker || line.bar_start {
                                    0.42
                                } else {
                                    0.24
                                } * detail_opacity;
                                let color = if line.meter_marker {
                                    meter_color.opacity(alpha)
                                } else {
                                    grid_color.opacity(alpha)
                                };
                                window.paint_quad(fill(rect, color));
                                #[cfg(feature = "ui-test-support")]
                                window.record_debug_bounds(
                                    format!("clip-grid-line-{}", line.frame),
                                    rect,
                                );
                            }
                            #[cfg(feature = "ui-test-support")]
                            if any_line {
                                let grid_bounds = Bounds::new(
                                    point(clip.bounds.left(), body_top),
                                    size(clip.bounds.size.width, body_h),
                                );
                                window.record_debug_bounds("clip-musical-grid", grid_bounds);
                            }
                        }
                    }
                    if clip.looping {
                        let target = loop_handles::MarkerPaintTarget {
                            bounds: clip.bounds,
                            visible: clip.visible_start..clip.visible_end,
                            detail_opacity,
                        };
                        if clip.is_midi {
                            if let Some(midi_clip) = track.midi_clips().get(clip.index) {
                                loop_handles::paint_midi_markers(
                                    target,
                                    midi_clip,
                                    &self.snapshot.project,
                                    window,
                                    active_theme,
                                );
                            }
                        } else if let Some(audio_clip) = track.clips().get(clip.index) {
                            loop_handles::paint_audio_markers(
                                target,
                                audio_clip,
                                &self.snapshot.project,
                                window,
                                active_theme,
                            );
                        }
                    }
                }
            });
        }

        let contents = self.paint_clip_contents_pass(
            ClipContentsPassArgs {
                bounds,
                lane_width,
                #[cfg(feature = "ui-test-support")]
                lane_height,
                scale,
                stroke,
                active_theme,
                view,
                track,
                track_height,
                #[cfg(feature = "ui-test-support")]
                drag_available,
                #[cfg(feature = "ui-test-support")]
                trim_admitted,
                wide_clips: &wide_clips,
                narrow_fades: &narrow_fades,
            },
            window,
        );
        // Release immutable borrow on `cx` before painting cached `ShapedLine` titles.
        drop(index_ref);
        let _ = view;
        self.paint_titles_and_selection_passes(
            TitlesAndSelectionPassArgs {
                bounds,
                viewport_end,
                lane_width,
                lane_height,
                scale,
                stroke,
                active_theme,
                track,
                track_height,
                #[cfg(feature = "ui-test-support")]
                drag_available,
                #[cfg(feature = "ui-test-support")]
                trim_admitted,
                #[cfg(feature = "ui-test-support")]
                header_hit_height,
                #[cfg(feature = "ui-test-support")]
                edge_trim_h,
                #[cfg(feature = "ui-test-support")]
                fade_key_held,
                #[cfg(feature = "ui-test-support")]
                time_selection_key_held,
                rem_size,
                font_size,
                line_height,
                wide_clips: &wide_clips,
                contents,
            },
            window,
            cx,
        );
    }
}
