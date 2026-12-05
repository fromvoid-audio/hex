//! Audio clip drag content, waveform source resolution, waveform body and interactive clip views.
use super::*;

pub(in crate::editor::tracks) struct ClipDragContentSpec<'a> {
    pub source: ClipPaintSource<'a>,
    pub destination: (u64, u64),
    pub visible: (u64, u64),
    pub fill: u32,
    pub pixel_width: f32,
    pub scale: f32,
    pub header_only: bool,
    pub on_backdrop: bool,
}

pub(in crate::editor::tracks) struct AudioClipBodySpec<'a> {
    pub clip: &'a Clip,
    pub visible: std::ops::Range<u64>,
    pub grid: Option<crate::editor::waveform::WaveformGrid>,
    pub ink: u32,
}

impl EditorView {
    pub(in crate::editor::tracks) fn clip_drag_content(
        &self,
        theme: impl theme::ThemeSource,
        state: &ViewState,
        spec: ClipDragContentSpec<'_>,
    ) -> Option<Div> {
        let ClipDragContentSpec {
            source,
            destination,
            visible,
            fill,
            pixel_width,
            scale,
            header_only,
            on_backdrop,
        } = spec;
        let (id, name, source_range) = match source {
            ClipPaintSource::Audio(clip) => (
                clip.id(),
                clip.name(),
                (clip.start(), clip.start().checked_add(clip.duration())?),
            ),
            ClipPaintSource::Midi(clip) => {
                let preview = state.midi_preview.get(clip.id())?;
                (
                    clip.id(),
                    clip.name(),
                    (preview.frame_start, preview.frame_end),
                )
            }
        };
        let active_theme = theme.active_theme();
        let (start, end) = clone_source_window(source_range, destination, visible)?;
        let mut content = div().absolute().inset_0().overflow_hidden();
        if header_only {
            return Some(content.child(self.clip_name_drag_header(
                id,
                name,
                fill,
                on_backdrop,
                active_theme,
            )));
        }
        match source {
            ClipPaintSource::Audio(clip) => {
                content = content.child(clip_waveform_body(self.audio_clip_body(
                    active_theme,
                    state,
                    AudioClipBodySpec {
                        clip,
                        visible: start..end,
                        grid: None,
                        ink: theme::waveform_ink_for_fill(fill),
                    },
                )));
                let fade = if clip.audio_edit().is_some() {
                    crate::editor::waveform::projected_fade_envelope_samples(
                        clip,
                        state.project.tempo_map(),
                        start,
                        end,
                        None,
                    )
                    .unwrap_or_default()
                } else {
                    fade_envelope_samples(clip.retained_fade(), clip.start(), start, end)
                };
                if !clip.retained_fade().is_neutral() && fade.len() >= 2 {
                    content = content.child(clip_fade_layer(
                        clip.id(),
                        fade,
                        self.fade_curve_active(clip.id()),
                        clip.active(),
                    ));
                }
            }
            ClipPaintSource::Midi(clip) => {
                // A group member is a projected copy; its notes are drawn
                // from the canonical clip it was captured from.
                let canonical = state.project.midi_clip(clip.id())?;
                let (shapes, fit) = self.loop_note_shapes(
                    &state.project,
                    canonical,
                    start,
                    end,
                    crate::editor::midi_loop_notes::merge_frames(end - start, pixel_width, scale),
                );
                let (notes, _) = midi_note_body(id, shapes, fit, true);
                content = content.child(clip_waveform_body(
                    notes.opacity(theme::clip_detail_opacity(canonical.active())),
                ));
            }
        }
        Some(content.child(self.clip_name_drag_header(id, name, fill, on_backdrop, active_theme)))
    }

    pub(in crate::editor) fn resolve_audio_waveform_source(
        &self,
        state: &ViewState,
        clip: &Clip,
        visible_start: u64,
        visible_end: u64,
    ) -> Option<(
        std::sync::Arc<hex_session::CachedWaveform>,
        crate::editor::waveform_geometry::WaveformMapping,
    )> {
        use crate::editor::waveform_geometry::{WaveformMapping, WaveformWindow};

        let waveform = state.waveforms.get(&clip.asset());
        let gain = self
            .waveform_clip_gain(clip)
            .filter(|gain| *gain != clip.gain());
        let fade = self.fade_preview(clip.id());
        let trim = self.fade_trim_preview(clip.id());
        let prepared = state.audio_clip_waveforms.get(&clip.id());
        let fallback = if let Some(prepared) = prepared {
            let root_offset = trim
                .and_then(Clip::audio_edit)
                .and_then(|edit| edit.projected_domain(state.project.tempo_map()).ok())
                .map_or(prepared.offset, |(_, _, offset, _)| offset);
            Some((
                std::sync::Arc::clone(&prepared.waveform),
                WaveformMapping::Prepared {
                    timeline_origin: clip.start(),
                    root_offset,
                    gain: gain.unwrap_or(clip.gain()),
                },
            ))
        } else {
            waveform
                .filter(|_| clip.audio_edit().is_none())
                .map(|waveform| {
                    if waveform.bounded_samples(0..1, 1).is_none()
                        && let Some(hex_session::AudioSourceBinding::VerifiedFile(file)) = state
                            .canonical_audio_source
                            .as_ref()
                            .and_then(|sources| sources.sources().get(&clip.asset()))
                        && let Some((src_start, src_end)) =
                            crate::editor::waveform_source::visible_clip_source_span(
                                clip,
                                clip.start(),
                                visible_start..visible_end,
                                waveform.source_frames(),
                            )
                        && let Some((window_start, detail_waveform)) = self
                            .timeline_caches
                            .waveform_detail_cache
                            .borrow()
                            .lookup_covering(file.waveform_detail_identity(), src_start, src_end)
                    {
                        return (
                            detail_waveform,
                            WaveformMapping::ClipDetail {
                                clip: clip.clone(),
                                timeline_origin: clip.start(),
                                gain: gain.map(hex_project::ClipGain::linear),
                                fade: Some(fade.unwrap_or(clip.retained_fade())),
                                window_start,
                                total_source_frames: waveform.source_frames(),
                            },
                        );
                    }
                    (
                        std::sync::Arc::clone(waveform),
                        WaveformMapping::Clip {
                            clip: clip.clone(),
                            timeline_origin: clip.start(),
                            gain: gain.map(hex_project::ClipGain::linear),
                            fade: Some(fade.unwrap_or(clip.retained_fade())),
                        },
                    )
                })
        };
        let events = self.arrangement_event_amplitude(clip);
        let event_source = prepared.and_then(|prepared| prepared.event_source.as_ref());
        let musical_source = if event_source.is_some_and(|source| source.musical_clock.is_some()) {
            crate::editor::waveform_musical_event::Projection::for_display(
                &state.project,
                clip,
                prepared,
                events.clone(),
                gain,
                fade,
            )
        } else {
            None
        };
        let source = if musical_source.is_none() {
            crate::editor::waveform_frame::Projection::for_display(
                &state.project,
                clip,
                waveform,
                prepared,
                fade,
                events.map(std::borrow::Cow::Owned),
                gain,
            )
        } else {
            None
        };
        if let Some((waveform, projection)) = musical_source {
            Some((
                waveform,
                WaveformMapping::MusicalEventFade {
                    projection,
                    clock: crate::editor::waveform_musical_event::Clock::Arrangement,
                    fallback: fallback.map(|(waveform, mapping)| {
                        std::sync::Arc::new(WaveformWindow {
                            waveform,
                            mapping,
                            visible: visible_start..visible_end,
                        })
                    }),
                },
            ))
        } else {
            match source {
                Some((waveform, projection)) => Some((
                    waveform,
                    WaveformMapping::Frame {
                        projection,
                        clock: crate::editor::waveform_frame::Clock::Arrangement,
                        fallback: fallback.map(|(waveform, mapping)| {
                            std::sync::Arc::new(WaveformWindow {
                                waveform,
                                mapping,
                                visible: visible_start..visible_end,
                            })
                        }),
                    },
                )),
                None => prepared
                    .and_then(|prepared| {
                        if let Some((waveform, view)) =
                            crate::editor::waveform_prepared_fade::PreparedMusicalFade::for_clip(
                                &state.project,
                                clip,
                                prepared,
                                fade,
                                gain.unwrap_or(clip.gain()),
                            )
                        {
                            return Some((waveform, WaveformMapping::PreparedMusicalFade(view)));
                        }
                        if let Some(view) =
                            crate::editor::waveform_prepared_fade::PreparedFade::for_clip(
                                &state.project,
                                clip,
                                prepared,
                                fade,
                                gain.unwrap_or(clip.gain()),
                            )
                        {
                            return Some((
                                std::sync::Arc::clone(&prepared.waveform),
                                WaveformMapping::PreparedFade(view),
                            ));
                        }
                        let exact = crate::editor::waveform_prepared_fade::PreparedExact::for_clip(
                            &state.project,
                            clip,
                            prepared,
                            fade,
                            trim,
                            gain.unwrap_or(clip.gain()),
                        )?;
                        Some((
                            std::sync::Arc::clone(&prepared.waveform),
                            WaveformMapping::PreparedExact(exact),
                        ))
                    })
                    .or(fallback),
            }
        }
    }

    pub(in crate::editor::tracks) fn audio_clip_body(
        &self,
        theme: impl theme::ThemeSource,
        state: &ViewState,
        spec: AudioClipBodySpec<'_>,
    ) -> Div {
        let AudioClipBodySpec {
            clip,
            visible,
            grid,
            ink,
        } = spec;
        let (visible_start, visible_end) = (visible.start, visible.end);
        if self.audio_scope_preview_active(clip.id(), state)
            && let Some(original) = state
                .project
                .clip(clip.id())
                .filter(|original| !std::ptr::eq(*original, clip))
        {
            return crate::editor::waveform::preview_waveform_view_cached(
                crate::editor::waveform::WaveformPreview {
                    original,
                    preview: clip,
                    tempo: state.project.tempo_map(),
                    asset: state.waveforms.get(&clip.asset()),
                    prepared: state.audio_clip_waveforms.get(&clip.id()),
                    ink,
                },
                visible_start,
                visible_end,
                std::rc::Rc::clone(&self.timeline_caches.waveform_geometry_cache),
                grid,
            )
            .unwrap_or_else(|| div().absolute().inset_0());
        }
        let displayed = self.resolve_audio_waveform_source(state, clip, visible_start, visible_end);
        let transient_fade = self.fade_preview(clip.id()).is_some();
        let body = match displayed {
            Some((waveform, mapping)) => {
                crate::editor::waveform::timeline_waveform_view_cached_transient(
                    waveform,
                    mapping,
                    visible_start,
                    visible_end,
                    std::rc::Rc::clone(&self.timeline_caches.waveform_geometry_cache),
                    grid,
                    ink,
                    transient_fade,
                )
            }
            None if clip.audio_edit().is_some() => div()
                .absolute()
                .inset_0()
                .text_xs()
                .child(theme::text("prepared waveform unavailable")),
            None => div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .px_1()
                .text_xs()
                .text_color(rgb(theme::color_in(theme, theme::PaletteRole::Muted)))
                .child(theme::text("missing media")),
        };
        crate::editor::waveform::clip_waveform_activity(
            body,
            self.displayed_clip_active(clip.id(), clip.active()),
        )
    }

    pub(in crate::editor::tracks) fn waveform_grid(
        &self,
        track: hex_project::TrackId,
        viewport: Viewport,
        scale: f32,
    ) -> Option<crate::editor::waveform::WaveformGrid> {
        let lane = self.timeline_caches.drag_lanes.get(&track)?;
        crate::editor::waveform::WaveformGrid::arrangement(
            viewport,
            lane.left,
            lane.width,
            scale,
            self.state.as_ref()?.project.sample_rate(),
        )
    }

    pub(in crate::editor::tracks) fn clip_view(
        &self,
        state: &ViewState,
        track: hex_project::TrackId,
        clip: &Clip,
        timeline: ClipViewTimeline<'_>,
        bars: &mut narrow_clips::Bars,
        cx: &mut Context<Self>,
    ) -> (
        gpui::AnyElement,
        Option<Div>,
        Option<crate::editor::clip_boundary::Notch>,
    ) {
        let ClipViewTimeline {
            viewport,
            grid,
            scale_factor,
            caption_rem_size,
        } = timeline;
        let clip = self.fade_trim_preview(clip.id()).unwrap_or(clip);
        let clip_id = clip.id();
        let selected = self.clip_is_selected(clip_id);
        let trim_preview_clip = self
            .audio_trim_display(track, Some(clip_id))
            .filter(|(original, _)| original.id() == clip_id)
            .map(|(_, preview)| preview);
        let active_trim_preview = trim_preview_clip.is_some();
        let Some(viewport_end) = viewport.end() else {
            return (
                div().id(("clip", clip_id.value())).into_any_element(),
                None,
                None,
            );
        };
        // Keep the interactive surface in the same place as the retained trim
        // preview while its canonical edit is still in flight.
        let display_clip = if self.interaction.pending_trim.is_some() {
            trim_preview_clip.as_ref().unwrap_or(clip)
        } else {
            clip
        };
        let Some(clip_end) = display_clip.start().checked_add(display_clip.duration()) else {
            return (
                div().id(("clip", clip_id.value())).into_any_element(),
                None,
                None,
            );
        };
        let visible_start = display_clip.start().max(viewport.start);
        let visible_end = clip_end.min(viewport_end);
        if visible_start >= visible_end || viewport.length == 0 {
            return (
                div().id(("clip", clip_id.value())).into_any_element(),
                None,
                None,
            );
        }
        let visible_frames = visible_end - visible_start;
        let left = (visible_start - viewport.start) as f64 / viewport.length as f64;
        let width = visible_frames as f64 / viewport.length as f64;
        let drag_payload = self
            .drag_available()
            .then(|| self.timeline_caches.drag_lanes.get(&track).copied())
            .flatten()
            .map(|lane| {
                (
                    ClipDragSource {
                        project_generation: self.project_generation,
                        revision: state.revision,
                        track,
                        clip: clip_id,
                        position: ClipPosition::Audio {
                            start: clip.start(),
                            duration: clip.duration(),
                        },
                        source_span: Default::default(),
                        viewport,
                        snap_grid: self.timeline_nav.snap_grid,
                        ghost_waveform: if clip.audio_edit().is_none() {
                            state.waveforms.get(&clip.asset()).cloned()
                        } else {
                            None
                        },
                    },
                    lane,
                )
            });
        let identity = state
            .project
            .track(track)
            .map_or(hex_project::ElementColor::default(), |t| t.color());
        let active_theme = theme::ActiveTheme::get(cx);
        let active = self.displayed_clip_active(clip.id(), clip.active());
        let header_fill =
            theme::clip_activity_fill(active_theme, identity, clip.flavor(), false, active);
        let waveform_ink = theme::clip_waveform_ink(
            active_theme,
            identity,
            theme::ClipWaveformBackground::Arrangement {
                flavor: clip.flavor(),
                selected,
            },
            active,
        );
        let fill = theme::arrangement_clip_activity_body_fill(header_fill, selected, active);
        let color = theme::clip_activity_outline(
            active_theme,
            active,
            if selected {
                theme::PaletteRole::Primary
            } else {
                theme::PaletteRole::ClipOutline
            },
        );
        let hover = theme::clip_activity_outline(
            active_theme,
            active,
            if selected {
                theme::PaletteRole::Primary
            } else {
                theme::PaletteRole::Text
            },
        );
        let detail_opacity = theme::clip_detail_opacity(active);
        let lane_width = self
            .timeline_caches
            .drag_lanes
            .get(&track)
            .map_or(0.0, |lane| lane.width);
        let clip_pixel_width = crate::editor::trim::rendered_clip_width(lane_width, width);
        let stroke = 1.0 / scale_factor.max(1.0);
        let narrow = !active_trim_preview
            && !self.fade_curve_active(clip_id)
            && !self.clip_name_is_editing(clip_id)
            && narrow_clips::is_narrow(clip_pixel_width, scale_factor);
        if narrow {
            bars.push(left..left + width, fill, selected);
        }
        let surface_width = if narrow { 0.0 } else { clip_pixel_width };
        let border = hex_widgets::rectangle_border_width(surface_width) > 0.0;
        let notch = crate::editor::clip_boundary::Notch::new(border && visible_end == clip_end);
        let mut content = hex_widgets::rectangle_surface(left as f32, width as f32, surface_width)
            .cursor(gpui::CursorStyle::Arrow)
            .opacity(if active_trim_preview { 0.0 } else { 1.0 })
            .left_0()
            .w_full()
            .border_l(px(if border { stroke } else { 0.0 }))
            .border_r(px(0.0))
            .bg(rgb(fill))
            .hover(move |style| {
                style.border_color(if border {
                    gpui::transparent_black()
                } else {
                    rgb(hover).into()
                })
            });
        content = content.border_color(rgb(color));
        if border || narrow {
            content = content
                .bg(gpui::transparent_black())
                .border_color(gpui::transparent_black());
        }
        let looping = loop_handles::audio_repeats(clip);
        if !narrow
            && !active_trim_preview
            && narrow_clips::shows_body_detail(lane_width, display_clip.duration(), viewport.length)
            && self.track_height(track) > crate::editor::track_layout::HEADER_ONLY_HEIGHT
        {
            content = content.children(
                aligned_clip_grid_layer(
                    active_theme,
                    grid,
                    visible_start,
                    visible_end,
                    stroke,
                    border,
                )
                .map(|grid| grid.opacity(detail_opacity)),
            );
            content = content.child(clip_waveform_body(self.audio_clip_body(
                active_theme,
                state,
                AudioClipBodySpec {
                    clip,
                    visible: visible_start..visible_end,
                    grid: self.waveform_grid(track, viewport, scale_factor),
                    ink: waveform_ink,
                },
            )));
        }
        // Held/acknowledged fade editing paints after every clip body. Keep the
        // overlay in this lane so automation opacity and clipping still apply.
        let raise_fade = !narrow
            && !self.tracks.automation_view.enabled
            && active
            && (self.interaction.fade_key_held || self.fade_curve_active(clip_id));
        let mut foreground = div().absolute().inset_0();
        let fade_preview = self.fade_preview(clip.id());
        let fade = fade_preview.unwrap_or(clip.retained_fade());
        if !active_trim_preview
            && self.track_height(track) > crate::editor::track_layout::HEADER_ONLY_HEIGHT
            && clip_pixel_width > 0.0
            && !fade.is_neutral()
        {
            let samples = if clip.audio_edit().is_some() {
                crate::editor::waveform::projected_fade_envelope_samples(
                    clip,
                    state.project.tempo_map(),
                    visible_start,
                    visible_end,
                    fade_preview
                        .map(|fade| (fade, state.project.arrangement_fade_edit_uses_outer(clip))),
                )
                .unwrap_or_default()
            } else {
                fade_envelope_samples(fade, clip.start(), visible_start, visible_end)
            };
            if samples.len() >= 2 {
                let layer = div().absolute().inset_0().child(clip_fade_layer(
                    clip.id(),
                    samples,
                    active
                        && (self.interaction.fade_key_held
                            || self.fade_curve_active(clip_id)
                            || self.is_fade_clip_hovered(track, clip_id)),
                    active,
                ));
                if raise_fade {
                    foreground = foreground.children([layer]);
                } else {
                    content = content.children([layer]);
                }
            }
        }
        let trim_handles = self.trim_handles(
            state,
            clip,
            crate::editor::trim::TrimHandleLayout {
                track,
                visible_start,
                visible_end,
                clip_width: clip_pixel_width,
                viewport,
                scale: scale_factor,
            },
            cx,
        );
        let hover_generation = self.project_generation;
        let header = if narrow {
            self.narrow_clip_header(track, clip_id, cx)
                .into_any_element()
        } else if border {
            self.clip_name_header_on_backdrop(
                crate::editor::clip_name::ClipNameHeader {
                    track,
                    clip: clip.id(),
                    name: clip.name(),
                    fill: header_fill,
                    notched: notch.enabled(),
                },
                caption_rem_size.is_some_and(|rem| {
                    crate::editor::clip_name::notched_label_is_clipped(
                        clip_pixel_width,
                        rem,
                        scale_factor,
                    )
                }),
                cx,
            )
            .into_any_element()
        } else {
            self.clip_name_header(track, clip.id(), clip.name(), header_fill, cx)
                .into_any_element()
        };
        let mut content = content
            .child(header)
            .when(!narrow && !active_trim_preview && looping, |content| {
                content.child(
                    loop_handles::audio_markers(
                        clip,
                        &state.project,
                        visible_start,
                        visible_end,
                        active_theme,
                    )
                    .opacity(detail_opacity),
                )
            })
            .id(("clip", clip_id.value()))
            .debug_selector(|| format!("clip-visual-{}", clip_id.value()))
            .on_mouse_move(
                cx.listener(move |view, event: &gpui::MouseMoveEvent, _, cx| {
                    if view.update_fade_hover(
                        track,
                        clip_id,
                        hover_generation,
                        Some(f32::from(event.position.y)),
                    ) {
                        cx.notify();
                    }
                }),
            )
            .on_hover(cx.listener(move |view, hovered: &bool, window, cx| {
                let pointer_y = hovered.then(|| f32::from(window.mouse_position().y));
                if view.update_fade_hover(track, clip_id, hover_generation, pointer_y) {
                    cx.notify();
                }
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    view.open_clip_context_menu(event.position, track, clip_id, window, cx);
                }),
            );
        let mut audio_drag_span = None;
        if let Some((payload, lane)) = drag_payload {
            let left_border = if border { stroke } else { 0.0 };
            audio_drag_span = Some(std::rc::Rc::clone(&payload.source_span));
            let move_surface = self
                .clip_drag_surface(
                    payload,
                    ClipDragSurfaceLayout {
                        lane,
                        visible_start,
                        visible_end,
                        source_start_frame: clip.start(),
                        source_start_beat: None,
                        viewport,
                        clip_id,
                    },
                    cx,
                )
                // Edge strips retain trimming beside the upper-third move header.
                .left(px(-left_border
                    + if !trim_handles.is_empty() && visible_start == clip.start() {
                        crate::editor::trim::handle_width(clip_pixel_width)
                    } else {
                        0.0
                    }))
                .right(px(if !trim_handles.is_empty() && visible_end == clip_end {
                    crate::editor::trim::handle_width(clip_pixel_width)
                } else {
                    0.0
                }));
            content = content.children([move_surface]).children(trim_handles);
        }
        if !narrow && !active_trim_preview {
            content = content.children(self.clip_gain_handle(
                state,
                track,
                clip,
                clip_pixel_width,
                viewport,
                cx,
            ));
        }
        if !narrow
            && !active_trim_preview
            && (self.track_height(track) > crate::editor::track_layout::HEADER_ONLY_HEIGHT
                || self.fade_curve_active(clip_id))
        {
            let handles = self.fade_handles(
                state,
                track,
                clip,
                (visible_start, visible_end),
                viewport,
                cx,
            );
            if raise_fade {
                foreground = foreground.children(handles);
            } else {
                content = content.children(handles);
            }
        }
        let foreground = raise_fade.then(|| {
            let border = hex_widgets::rectangle_border_width(clip_pixel_width);
            div()
                .absolute()
                .left(relative(left as f32))
                .w(relative(width as f32))
                .top_0()
                .bottom_0()
                .overflow_hidden()
                .child(
                    div()
                        .absolute()
                        // Match the clip body's physical-pixel leading border
                        // and separately painted trailing edge.
                        .left(px(if border > 0.0 { stroke } else { 0.0 }))
                        .right_0()
                        .top(px(border))
                        .bottom(px(border))
                        .children([foreground]),
                )
        });
        let content = observe_clip_drag_span(content, audio_drag_span);
        (
            if narrow {
                content
                    .left(relative(left as f32))
                    .w(relative(width as f32))
                    .into_any_element()
            } else if border {
                crate::editor::clip_boundary::backdrop_shell(
                    content,
                    left as f32,
                    width as f32,
                    crate::editor::clip_boundary::Backdrop {
                        body: fill,
                        header: header_fill,
                        outline: color,
                        hover_outline: hover,
                        stroke,
                        header_height: crate::editor::clip_name::CLIP_NAME_HEIGHT,
                        header_gradient: if !active_trim_preview {
                            crate::editor::clip_header_loop::audio(
                                clip,
                                state.project.tempo_map(),
                                visible_start..visible_end,
                                clip_pixel_width * scale_factor,
                            )
                        } else {
                            None
                        },
                        notch: notch.clone(),
                    },
                    !active_trim_preview,
                    move || format!("clip-trailing-{}", clip_id.value()),
                )
                .into_any_element()
            } else {
                clip_boundary_shell(
                    content,
                    BoundaryShell {
                        left: left as f32,
                        width: width as f32,
                        stroke,
                        color,
                        hover,
                        visible: !active_trim_preview,
                        native_leading: false,
                        bottom_inset: 0.0,
                    },
                    move || format!("clip-trailing-{}", clip_id.value()),
                )
                .into_any_element()
            },
            foreground,
            (!narrow && !active_trim_preview).then_some(notch),
        )
    }
}
