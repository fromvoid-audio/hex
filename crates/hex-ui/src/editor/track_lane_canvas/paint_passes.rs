//! Clip content, title, selection, and live recording paint passes for `TrackLaneCanvas`.
use super::*;

use super::paint_recording::RecordingLayout;

pub(super) struct ClipContentsPassArgs<'a> {
    pub(super) bounds: Bounds<Pixels>,
    pub(super) lane_width: f32,
    #[cfg(feature = "ui-test-support")]
    pub(super) lane_height: f32,
    pub(super) scale: f32,
    pub(super) stroke: f32,
    pub(super) active_theme: theme::ActiveTheme,
    pub(super) view: &'a EditorView,
    pub(super) track: &'a Track,
    pub(super) track_height: f32,
    #[cfg(feature = "ui-test-support")]
    pub(super) drag_available: bool,
    #[cfg(feature = "ui-test-support")]
    pub(super) trim_admitted: bool,
    pub(super) wide_clips: &'a [WideClipPlan],
    pub(super) narrow_fades: &'a [(usize, Bounds<Pixels>, u64, u64, bool)],
}

pub(super) struct ClipContentsPassOutput {
    pub(super) title_cache_rc:
        Rc<std::cell::RefCell<super::super::clip_title_cache::ClipTitleCache>>,
    pub(super) missing_labels: Vec<(&'static str, Bounds<Pixels>)>,
}

pub(super) struct TitlesAndSelectionPassArgs<'a> {
    pub(super) bounds: Bounds<Pixels>,
    pub(super) viewport_end: u64,
    pub(super) lane_width: f32,
    pub(super) lane_height: f32,
    pub(super) scale: f32,
    pub(super) stroke: f32,
    pub(super) active_theme: theme::ActiveTheme,
    pub(super) track: &'a Track,
    pub(super) track_height: f32,
    #[cfg(feature = "ui-test-support")]
    pub(super) drag_available: bool,
    #[cfg(feature = "ui-test-support")]
    pub(super) trim_admitted: bool,
    #[cfg(feature = "ui-test-support")]
    pub(super) header_hit_height: f32,
    #[cfg(feature = "ui-test-support")]
    pub(super) edge_trim_h: f32,
    #[cfg(feature = "ui-test-support")]
    pub(super) fade_key_held: bool,
    #[cfg(feature = "ui-test-support")]
    pub(super) time_selection_key_held: bool,
    pub(super) rem_size: f32,
    pub(super) font_size: Pixels,
    pub(super) line_height: Pixels,
    pub(super) wide_clips: &'a [WideClipPlan],
    pub(super) contents: ClipContentsPassOutput,
}

impl TrackLaneCanvas {
    pub(super) fn paint_clip_contents_pass(
        &self,
        args: ClipContentsPassArgs<'_>,
        window: &mut Window,
    ) -> ClipContentsPassOutput {
        let ClipContentsPassArgs {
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
            wide_clips,
            narrow_fades,
        } = args;
        let title_cache_rc = Rc::clone(&view.timeline_caches.clip_title_cache);
        let mut missing_labels: Vec<(&'static str, Bounds<Pixels>)> = Vec::new();
        // PASS 3: Audio waveforms, MIDI notes/tiles, and non-raised fade overlays.
        // Build the waveform sampling grid directly from live lane bounds so it
        // shares the exact coordinate origin and width as PASS 2 musical grid lines.
        let waveform_grid = waveform::WaveformGrid::arrangement(
            self.viewport,
            f32::from(bounds.left()),
            lane_width,
            scale,
            self.snapshot.project.sample_rate(),
        );
        for clip in wide_clips {
            if !clip.is_midi {
                let Some(audio_clip) = track.clips().get(clip.index) else {
                    continue;
                };
                if clip.shows_detail {
                    let y_border = if clip.border { 1.0 } else { 0.0 };
                    let body_top = clip.bounds.top()
                        + px(y_border + super::super::clip_name::CLIP_NAME_HEIGHT);
                    let body_bottom = (clip.bounds.bottom() - px(y_border)).max(body_top);
                    let body_bounds = Bounds::new(
                        point(
                            clip.bounds.left() + px(if clip.border { stroke } else { 0.0 }),
                            body_top,
                        ),
                        size(
                            px((clip.pixel_width - if clip.border { stroke } else { 0.0 })
                                .max(0.0)),
                            body_bottom - body_top,
                        ),
                    );
                    let frame_x = |frame: u64| {
                        bounds.left()
                            + px(snap_px(
                                (frame - self.viewport.start) as f64 / self.viewport.length as f64
                                    * f64::from(lane_width),
                                scale,
                            ))
                    };
                    for tile in super::super::waveform_detail_cache::arrangement_tiles(
                        &self.snapshot,
                        audio_clip,
                        clip.visible_start..clip.visible_end,
                        self.viewport.length,
                    ) {
                        let visible_start = tile.start.max(clip.visible_start);
                        let visible_end = tile.end.min(clip.visible_end);
                        // Mask only the shared seam. The grid and clip envelope remain
                        // continuous, including the neighbor columns used for interpolation.
                        let mut tile_bounds = body_bounds;
                        if visible_end < clip.visible_end {
                            tile_bounds.size.width = frame_x(visible_end) - body_bounds.left();
                        }
                        if visible_start > clip.visible_start {
                            let left = frame_x(visible_start);
                            tile_bounds.size.width = tile_bounds.right() - left;
                            tile_bounds.origin.x = left;
                        }
                        let Some((waveform_data, mapping)) = view.resolve_audio_waveform_source(
                            &self.snapshot,
                            audio_clip,
                            tile.start,
                            tile.end,
                        ) else {
                            let label = if audio_clip.audio_edit().is_some() {
                                "prepared waveform unavailable"
                            } else {
                                "missing media"
                            };
                            missing_labels.push((label, body_bounds));
                            break;
                        };
                        waveform::paint_timeline_waveform_cached(
                            waveform::TimelineWaveformPaint {
                                bounds: tile_bounds,
                                waveform: &waveform_data,
                                mapping: &mapping,
                                visible_start,
                                visible_end,
                                cache: &view.timeline_caches.waveform_geometry_cache,
                                grid: waveform_grid,
                                ink: clip.waveform_ink,
                                active: clip.active,
                            },
                            window,
                            active_theme,
                        );
                    }
                    #[cfg(feature = "ui-test-support")]
                    window.record_debug_bounds("clip-waveform-body", body_bounds);
                }
                // Non-raised fade overlay.
                let fade = view
                    .fade_preview(audio_clip.id())
                    .unwrap_or(audio_clip.retained_fade());
                if track_height > super::super::track_layout::HEADER_ONLY_HEIGHT
                    && clip.pixel_width > 0.0
                    && !fade.is_neutral()
                {
                    let samples = if audio_clip.audio_edit().is_some() {
                        projected_fade_envelope_samples(
                            audio_clip,
                            self.snapshot.project.tempo_map(),
                            clip.visible_start,
                            clip.visible_end,
                            None,
                        )
                        .unwrap_or_default()
                    } else {
                        fade_envelope_samples(
                            fade,
                            audio_clip.start(),
                            clip.visible_start,
                            clip.visible_end,
                        )
                    };
                    if samples.len() >= 2 {
                        paint_fade_overlay(clip.bounds, &samples, false, clip.active, window);
                        #[cfg(feature = "ui-test-support")]
                        {
                            let shade_bounds = Bounds::new(
                                point(
                                    clip.bounds.left(),
                                    clip.bounds.top()
                                        + px(super::super::clip_name::CLIP_NAME_HEIGHT),
                                ),
                                size(
                                    clip.bounds.size.width,
                                    (clip.bounds.size.height
                                        - px(super::super::clip_name::CLIP_NAME_HEIGHT))
                                    .max(px(0.0)),
                                ),
                            );
                            window.record_debug_bounds(
                                format!("clip-fade-shade-{}", audio_clip.id().value()),
                                shade_bounds,
                            );
                        }
                    }
                }
            } else if clip.shows_detail {
                let Some(midi_clip) = track.midi_clips().get(clip.index) else {
                    continue;
                };
                let y_border = if clip.border { 1.0 } else { 0.0 };
                let body_top =
                    clip.bounds.top() + px(y_border + super::super::clip_name::CLIP_NAME_HEIGHT);
                let body_bottom = (clip.bounds.bottom() - px(y_border)).max(body_top);
                let body_bounds = Bounds::new(
                    point(
                        clip.bounds.left() + px(if clip.border { stroke } else { 0.0 }),
                        body_top,
                    ),
                    size(
                        px((clip.pixel_width - if clip.border { stroke } else { 0.0 }).max(0.0)),
                        body_bottom - body_top,
                    ),
                );
                let merge_frames = super::super::midi_loop_notes::merge_frames(
                    clip.visible_end.saturating_sub(clip.visible_start),
                    clip.pixel_width,
                    scale,
                );
                let visible_notes = match view.midi_editor.visible_notes.try_borrow_mut() {
                    Ok(mut cache) => cache.get_tiled(
                        &self.snapshot.project,
                        midi_clip,
                        clip.visible_start,
                        clip.visible_end,
                        merge_frames,
                    ),
                    Err(_) => super::super::midi_loop_notes::visible_notes_tiled(
                        &self.snapshot.project,
                        midi_clip,
                        clip.visible_start,
                        clip.visible_end,
                        merge_frames,
                    )
                    .ok()
                    .map(Rc::new),
                };
                if let Some(visible_notes) = visible_notes {
                    let note_ink = crate::editor::midi_loop_notes::NoteInks::new(
                        active_theme,
                        clip.body_fill,
                        clip.active,
                    );

                    let fit = visible_notes.fit;
                    let clipped_body = body_bounds.intersect(&window.content_mask().bounds);
                    if !clipped_body.is_empty() {
                        window.with_content_mask(
                            Some(ContentMask {
                                bounds: clipped_body,
                            }),
                            |window| {
                                if !visible_notes.intervals.is_empty() {
                                    with_lane_layer(body_bounds, window, |window| {
                                        let mut notes: Vec<_> = visible_notes
                                            .intervals
                                            .iter()
                                            .filter_map(|&(n_start, n_end, row)| {
                                                let (x, w, row) = row.shape(
                                                    n_start,
                                                    n_end,
                                                    clip.visible_start,
                                                    clip.visible_end,
                                                )?;
                                                super::super::midi_thumbnail::paint_bounds(
                                                    body_bounds,
                                                    x,
                                                    w,
                                                    row.pitch,
                                                    fit,
                                                    scale,
                                                )
                                                .map(|rect| (rect, row))
                                            })
                                            .collect();
                                        let following =
                                            super::super::midi_loop_notes::FollowingTiles {
                                                notes: Rc::clone(&visible_notes),
                                                visible: (clip.visible_start, clip.visible_end),
                                            };
                                        super::super::midi_thumbnail::separate_notes(
                                            &mut notes,
                                            scale,
                                            |row| following.first_left(row, body_bounds, scale),
                                        );
                                        for (rect, row) in notes {
                                            window
                                                .paint_quad(fill(rect, note_ink.color(row.active)));
                                        }
                                    });
                                }
                                if visible_notes.tiles.is_some() {
                                    super::super::midi_loop_notes::paint_tiles(
                                        window,
                                        &view.midi_editor.tile_images,
                                        &self.snapshot.project,
                                        midi_clip.id(),
                                        &visible_notes,
                                        body_bounds,
                                        (clip.visible_start, clip.visible_end),
                                        note_ink,
                                    );
                                }
                            },
                        );
                    }
                    #[cfg(feature = "ui-test-support")]
                    {
                        window.record_debug_bounds("clip-waveform-body", body_bounds);
                        if !visible_notes.intervals.is_empty() || visible_notes.tiles.is_some() {
                            window.record_debug_bounds(
                                format!("clip-notes-{}", midi_clip.id().value()),
                                body_bounds,
                            );
                        }
                    }
                }
            }
        }
        for &(idx, clip_bounds, vis_start, vis_end, active) in narrow_fades {
            let Some(audio_clip) = track.clips().get(idx) else {
                continue;
            };
            let fade = view
                .fade_preview(audio_clip.id())
                .unwrap_or(audio_clip.retained_fade());
            let samples = if audio_clip.audio_edit().is_some() {
                projected_fade_envelope_samples(
                    audio_clip,
                    self.snapshot.project.tempo_map(),
                    vis_start,
                    vis_end,
                    None,
                )
                .unwrap_or_default()
            } else {
                fade_envelope_samples(fade, audio_clip.start(), vis_start, vis_end)
            };
            if samples.len() >= 2 {
                paint_fade_overlay(clip_bounds, &samples, false, active, window);
                #[cfg(feature = "ui-test-support")]
                {
                    let shade_bounds = Bounds::new(
                        point(
                            clip_bounds.left(),
                            clip_bounds.top() + px(super::super::clip_name::CLIP_NAME_HEIGHT),
                        ),
                        size(
                            clip_bounds.size.width,
                            (clip_bounds.size.height
                                - px(super::super::clip_name::CLIP_NAME_HEIGHT))
                            .max(px(0.0)),
                        ),
                    );
                    window.record_debug_bounds(
                        format!("clip-fade-shade-{}", audio_clip.id().value()),
                        shade_bounds,
                    );
                }
            }
        }
        // Record loop handle debug bounds for wide clips while `view` is still in scope.
        #[cfg(feature = "ui-test-support")]
        if drag_available && trim_admitted {
            let lane_bounds = super::super::drag::LaneBounds {
                left: f32::from(bounds.left()),
                top: f32::from(bounds.top()),
                width: lane_width,
                height: lane_height,
            };
            for clip in wide_clips {
                if !clip.looping || trim::handle_width(clip.pixel_width) <= 0.0 {
                    continue;
                }
                let controls = if clip.is_midi {
                    track.midi_clips().get(clip.index).and_then(|c| {
                        loop_handles::midi_controls(
                            c,
                            &self.snapshot.project,
                            lane_bounds,
                            self.viewport,
                        )
                    })
                } else {
                    track.clips().get(clip.index).and_then(|c| {
                        loop_handles::audio_controls(
                            c,
                            &self.snapshot.project,
                            lane_bounds,
                            self.viewport,
                        )
                    })
                };
                if let Some(controls) = controls {
                    for handle in controls.handles.into_iter().flatten() {
                        let kind_str = match handle.kind {
                            LoopHandleKind::FirstBoundary => "cycle",
                            LoopHandleKind::Outer => "outer",
                        };
                        let sel = format!(
                            "{}clip-loop-{kind_str}-{}",
                            if clip.is_midi { "midi-" } else { "" },
                            clip.id.value()
                        );
                        let rect = Bounds::new(
                            point(
                                clip.bounds.left() + px(handle.left),
                                clip.bounds.top() + px(handle.top),
                            ),
                            size(px(loop_handles::WIDTH), px(handle.height)),
                        );
                        window.record_debug_bounds(sel, rect);
                    }
                }
            }
        }
        ClipContentsPassOutput {
            title_cache_rc,
            missing_labels,
        }
    }

    pub(super) fn paint_titles_and_selection_passes(
        &self,
        args: TitlesAndSelectionPassArgs<'_>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let TitlesAndSelectionPassArgs {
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
            wide_clips,
            contents:
                ClipContentsPassOutput {
                    title_cache_rc,
                    missing_labels,
                },
        } = args;
        // PASS 4: Cached shaped clip titles, missing-media notices & alias badges in ONE paint_layer.
        if !wide_clips.is_empty() || !missing_labels.is_empty() {
            with_lane_layer(bounds, window, |window| {
                let mut title_cache = title_cache_rc.try_borrow_mut().ok();
                if let Some(cache) = title_cache.as_mut() {
                    let muted_color = theme::color_in(active_theme, theme::PaletteRole::Muted);
                    for (label, body_bounds) in &missing_labels {
                        cache.paint_clipped(
                            label,
                            *body_bounds,
                            super::super::clip_title_cache::TitlePaintStyle {
                                font_size,
                                line_height,
                                color: muted_color,
                            },
                            window,
                            cx,
                        );
                    }
                }
                for clip in wide_clips {
                    if clip.linked {
                        let stripe = Bounds::new(
                            point(
                                clip.bounds.left(),
                                clip.bounds.top() + px(super::super::clip_name::CLIP_NAME_HEIGHT)
                                    - px(2.0),
                            ),
                            size(clip.bounds.size.width, px(2.0)),
                        )
                        .intersect(&clip.bounds);
                        window.paint_quad(fill(
                            stripe,
                            rgb(theme::color_in(active_theme, theme::PaletteRole::Primary)),
                        ));
                        #[cfg(feature = "ui-test-support")]
                        window.record_debug_bounds(
                            format!("linked-stripe-{}", clip.id.value()),
                            stripe,
                        );
                    }
                    if clip.has_alias && clip.pixel_width >= 14.0 {
                        paint_alias_badge(
                            clip.id,
                            clip.bounds,
                            clip.header_fill,
                            clip.active,
                            active_theme,
                            clip.notched,
                            window,
                        );
                    }
                    let omit_label = clip.notched
                        && super::super::clip_name::notched_label_is_clipped(
                            clip.pixel_width,
                            rem_size,
                            scale,
                        );
                    if omit_label {
                        continue;
                    }
                    let name = if clip.is_midi {
                        track.midi_clips().get(clip.index).map(MidiClip::name)
                    } else {
                        track.clips().get(clip.index).map(Clip::name)
                    };
                    let Some(name) = name else {
                        continue;
                    };
                    let pad_left = 4.0 + if clip.border { stroke } else { 0.0 };
                    let pad_right = if clip.has_alias {
                        if clip.notched { 20.0 } else { 15.0 }
                    } else if clip.notched {
                        6.0
                    } else {
                        4.0
                    };
                    let text_width = clip.pixel_width - pad_left - pad_right;
                    if text_width <= 1.0 {
                        continue;
                    }
                    let text_bounds = Bounds::new(
                        point(clip.bounds.left() + px(pad_left), clip.bounds.top()),
                        size(
                            px(text_width),
                            px(super::super::clip_name::CLIP_NAME_HEIGHT)
                                .min(clip.bounds.size.height),
                        ),
                    );
                    let text_color =
                        theme::clip_activity_text(active_theme, clip.header_fill, clip.active);
                    if let Some(cache) = title_cache.as_mut() {
                        cache.paint_clipped(
                            name,
                            text_bounds,
                            super::super::clip_title_cache::TitlePaintStyle {
                                font_size,
                                line_height,
                                color: text_color,
                            },
                            window,
                            cx,
                        );
                    }
                    #[cfg(feature = "ui-test-support")]
                    window.record_debug_bounds(
                        format!("clip-name-label-{}", clip.id.value()),
                        text_bounds,
                    );
                }
            });
        }

        // PASS 5: Selected clip borders & trailing edges painted LAST so the
        // Primary selection stroke always wins over adjacent clips.
        let any_selected = wide_clips.iter().any(|c| c.selected);
        if any_selected {
            with_lane_layer(bounds, window, |window| {
                for clip in wide_clips.iter().filter(|c| c.selected) {
                    let outline_color = Hsla::from(rgb(clip.outline));
                    if clip.border {
                        let cut = if clip.notched {
                            clip_boundary::corner_extent(clip.pixel_width, lane_height)
                        } else {
                            0.0
                        };
                        clip_boundary::paint_trailing_with_cut(
                            clip.bounds,
                            stroke,
                            clip.notched.then_some(cut),
                            outline_color,
                            window,
                        );
                        #[cfg(feature = "ui-test-support")]
                        {
                            let edge = Bounds::new(
                                point(clip.bounds.right(), clip.bounds.top()),
                                size(px(stroke), clip.bounds.size.height),
                            );
                            let sel = if clip.is_midi {
                                format!("midi-clip-selected-trailing-{}", clip.id.value())
                            } else {
                                format!("clip-selected-trailing-{}", clip.id.value())
                            };
                            window.record_debug_bounds(sel, edge);
                        }
                    } else {
                        let trailing = Bounds::new(
                            point(clip.bounds.right(), clip.bounds.top()),
                            size(px(stroke), clip.bounds.size.height),
                        );
                        window.paint_quad(fill(trailing, outline_color));
                    }
                }
            });
        }

        // Record test-support debug bounds for wide clips (compiled out in release!).
        #[cfg(feature = "ui-test-support")]
        for clip in wide_clips {
            let visual_sel = if clip.is_midi {
                format!("midi-clip-visual-{}", clip.id.value())
            } else {
                format!("clip-visual-{}", clip.id.value())
            };
            window.record_debug_bounds(visual_sel, clip.bounds);
            let trailing_sel = if clip.is_midi {
                format!("midi-clip-trailing-{}", clip.id.value())
            } else {
                format!("clip-trailing-{}", clip.id.value())
            };
            let trailing_edge = Bounds::new(
                point(clip.bounds.right(), clip.bounds.top()),
                size(px(stroke), clip.bounds.size.height),
            );
            window.record_debug_bounds(trailing_sel, trailing_edge);
            let header_bounds = if clip.border {
                Bounds::from_corners(
                    point(clip.bounds.left() + px(stroke - 1.0), clip.bounds.top()),
                    point(
                        clip.bounds.right() + px(1.0),
                        clip.bounds.top()
                            + px(super::super::clip_name::CLIP_NAME_HEIGHT)
                                .min(clip.bounds.size.height),
                    ),
                )
            } else {
                Bounds::new(
                    clip.bounds.origin,
                    size(
                        clip.bounds.size.width,
                        px(super::super::clip_name::CLIP_NAME_HEIGHT).min(clip.bounds.size.height),
                    ),
                )
            };
            window.record_debug_bounds(format!("clip-name-{}", clip.id.value()), header_bounds);
            if drag_available {
                let hw = if trim_admitted {
                    trim::handle_width(clip.pixel_width)
                } else {
                    0.0
                };
                let left_inset = if hw > 0.0 && clip.visible_start == clip.clip_start {
                    hw
                } else {
                    0.0
                };
                let right_inset = if hw > 0.0 && clip.visible_end == clip.clip_end {
                    hw
                } else {
                    0.0
                };
                let move_bounds = Bounds::new(
                    point(clip.bounds.left() + px(left_inset), clip.bounds.top()),
                    size(
                        px((clip.pixel_width - left_inset - right_inset).max(0.0)),
                        px(header_hit_height).min(clip.bounds.size.height),
                    ),
                );
                window.record_debug_bounds(
                    format!("clip-drag-surface-{}", clip.id.value()),
                    move_bounds,
                );
                if hw > 0.0 {
                    if clip.visible_start == clip.clip_start {
                        let left_rect = Bounds::new(
                            clip.bounds.origin,
                            size(px(hw), px(edge_trim_h).min(clip.bounds.size.height)),
                        );
                        let sel = if clip.is_midi {
                            format!("midi-clip-trim-left-{}", clip.id.value())
                        } else {
                            format!("clip-trim-left-{}", clip.id.value())
                        };
                        window.record_debug_bounds(sel, left_rect);
                    }
                    if clip.visible_end == clip.clip_end {
                        let right_rect = Bounds::new(
                            point(clip.bounds.right() - px(hw), clip.bounds.top()),
                            size(px(hw), px(edge_trim_h).min(clip.bounds.size.height)),
                        );
                        let sel = if clip.is_midi {
                            format!("midi-clip-trim-right-{}", clip.id.value())
                        } else {
                            format!("clip-trim-right-{}", clip.id.value())
                        };
                        window.record_debug_bounds(sel, right_rect);
                    }
                }
            }
            if !clip.is_midi
                && clip.pixel_width >= 28.0
                && track_height > super::super::track_layout::HEADER_ONLY_HEIGHT
                && !fade_key_held
                && !time_selection_key_held
            {
                let gain_rect = Bounds::new(
                    point(clip.bounds.left() + px(9.0), clip.bounds.top()),
                    size(
                        px((clip.pixel_width - 18.0).max(0.0)),
                        px(4.0).min(clip.bounds.size.height),
                    ),
                );
                window.record_debug_bounds(
                    format!("clip-gain-handle-{}", clip.id.value()),
                    gain_rect,
                );
            }
        }

        self.paint_recording_preview(
            active_theme,
            track,
            RecordingLayout {
                bounds,
                viewport_end,
                lane_width,
                scale,
                stroke,
                track_height,
            },
            window,
            cx,
        );
    }
}
