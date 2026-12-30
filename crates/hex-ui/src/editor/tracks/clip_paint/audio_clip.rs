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
        let (id, name, active, source_range) = match source {
            ClipPaintSource::Audio(clip) => (
                clip.id(),
                clip.name(),
                clip.active(),
                (clip.start(), clip.start().checked_add(clip.duration())?),
            ),
            ClipPaintSource::Midi(clip) => {
                let preview = state.midi_preview.get(clip.id())?;
                (
                    clip.id(),
                    clip.name(),
                    clip.active(),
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
                active,
                on_backdrop,
                active_theme,
            )));
        }
        match source {
            ClipPaintSource::Audio(clip) => {
                content = content.children(self.passive_audio_layers(
                    active_theme,
                    state,
                    clip,
                    start..end,
                    fill,
                ));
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
                let note_ink = crate::editor::midi_loop_notes::NoteInks::new(
                    active_theme,
                    fill,
                    canonical.active(),
                );
                let (notes, _) = midi_note_body(id, shapes, fit, note_ink, true, None);
                content = content.child(clip_waveform_body(notes));
            }
        }
        Some(content.child(self.clip_name_drag_header(
            id,
            name,
            fill,
            active,
            on_backdrop,
            active_theme,
        )))
    }

    /// The waveform and fade of `clip` for `visible`, in its own timeline frames.
    /// Shared by every preview that shows a clip, or a part of it, elsewhere.
    pub(in crate::editor::tracks) fn passive_audio_layers(
        &self,
        theme: impl theme::ThemeSource,
        state: &ViewState,
        clip: &Clip,
        visible: std::ops::Range<u64>,
        fill: u32,
    ) -> Vec<gpui::AnyElement> {
        let (start, end) = (visible.start, visible.end);
        let body = clip_waveform_body(self.audio_clip_body(
            theme,
            state,
            AudioClipBodySpec {
                clip,
                visible,
                grid: None,
                ink: theme::waveform_ink_for_fill(fill),
            },
        ));
        let mut layers = vec![body.into_any_element()];
        if clip.retained_fade().is_neutral() {
            return layers;
        }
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
        if fade.len() >= 2 {
            layers.push(
                clip_fade_layer(
                    clip.id(),
                    fade,
                    self.fade_curve_active(clip.id()),
                    clip.active(),
                )
                .into_any_element(),
            );
        }
        layers
    }

    /// The parts of `clip` that stay behind while `moved` is dragged away.
    pub(in crate::editor::tracks) fn audio_move_residuals(
        &self,
        theme: impl theme::ThemeSource,
        state: &ViewState,
        track: &Track,
        clip: &Clip,
        moved: (u64, u64),
        timeline: ClipViewTimeline<'_>,
    ) -> Vec<Div> {
        let theme = theme.active_theme();
        let (Some(end), Some(viewport_end)) = (
            clip.start().checked_add(clip.duration()),
            timeline.viewport.end(),
        ) else {
            return Vec::new();
        };
        let track_id = track.id();
        let active = self.displayed_clip_active(clip.id(), clip.active());
        let fill = theme::clip_activity_fill(theme, track.color(), clip.flavor(), false, active);
        time_fragments_outside(clip.start(), end, moved)
            .into_iter()
            .flatten()
            .filter_map(|interval| {
                passive_audio_fragment(
                    PassiveFragmentLane {
                        lane_width: self
                            .timeline_caches
                            .drag_lanes
                            .get(&track_id)
                            .map_or(0.0, |lane| lane.width),
                        scale: timeline.scale_factor,
                        fill,
                        viewport: timeline.viewport,
                        viewport_end,
                        grid: timeline.grid,
                        header_only: self.track_body_height(track_id)
                            <= crate::editor::track_layout::HEADER_ONLY_HEIGHT,
                    },
                    PassiveAudioClip {
                        name: clip.name(),
                        active,
                        source_interval: interval,
                        timeline_interval: interval,
                    },
                    |visible| self.passive_audio_layers(theme, state, clip, visible, fill),
                    format!(
                        "time-move-audio-residual-{}-{}",
                        track_id.value(),
                        interval.0
                    ),
                    theme,
                )
            })
            .collect()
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
        // Prepared output belongs to the accepted placement. A slide must
        // project the shifted reads over source PCM, never those stale peaks.
        let prepared = state
            .audio_clip_waveforms
            .get(&clip.id())
            .filter(|_| !self.displaying_audio_slide(clip.id()));
        if let Some(prepared) = prepared
            && let Some(projection) = crate::editor::waveform_loop::LoopProjection::shared_root(
                clip,
                state.project.tempo_map(),
                prepared,
                gain,
            )
        {
            return Some((
                std::sync::Arc::clone(&prepared.waveform),
                WaveformMapping::Loop(std::sync::Arc::new(projection)),
            ));
        }
        let mut fallback = if let Some(prepared) = prepared {
            // Prepared peaks belong to the accepted placement. A lower fade
            // handle crops that output, even when the processing domain repeats.
            let timeline_origin = if trim.is_some() {
                state.project.clip(clip.id())?.start()
            } else {
                clip.start()
            };
            Some((
                std::sync::Arc::clone(&prepared.waveform),
                WaveformMapping::Prepared {
                    timeline_origin,
                    root_offset: prepared.offset,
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
                            fade_bounds: None,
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
            let frame_detail = if prepared.is_none()
                && waveform.is_some_and(|w| w.bounded_samples(0..1, 1).is_none())
                && let Some(hex_session::AudioSourceBinding::VerifiedFile(file)) = state
                    .canonical_audio_source
                    .as_ref()
                    .and_then(|sources| sources.sources().get(&clip.asset()))
                && let Some((src_start, src_end)) =
                    crate::editor::waveform_frame::visible_source_span(
                        &state.project,
                        clip,
                        events.as_ref(),
                        visible_start..visible_end,
                        crate::editor::waveform_frame::Clock::Arrangement,
                    ) {
                self.timeline_caches
                    .waveform_detail_cache
                    .borrow()
                    .lookup_covering(file.waveform_detail_identity(), src_start, src_end)
            } else {
                None
            };
            let project_frames = |detail| {
                crate::editor::waveform_frame::Projection::for_display_with_detail(
                    &state.project,
                    clip,
                    crate::editor::waveform_frame::DisplaySources {
                        original: waveform,
                        detail,
                        prepared,
                    },
                    crate::editor::waveform_frame::DisplayOverrides {
                        fade,
                        events: events.as_ref().map(std::borrow::Cow::Borrowed),
                        gain,
                    },
                )
            };
            // A detail window can end inside the columns painted beside the
            // view. An edited clip then needs the whole-file overview, since
            // its raw peaks cannot stand in for the projected events.
            if frame_detail.is_some() && fallback.is_none() {
                fallback = project_frames(None).map(|(waveform, projection)| {
                    (
                        waveform,
                        WaveformMapping::Frame {
                            projection,
                            clock: crate::editor::waveform_frame::Clock::Arrangement,
                            fallback: None,
                        },
                    )
                });
            }
            project_frames(
                frame_detail
                    .as_ref()
                    .map(|(window_start, waveform)| (*window_start, waveform)),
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

    /// Use the same bounded tiles as the stationary lane. Unsupported
    /// transforms fall through to the accepted processing-root preview.
    fn slide_waveform_body(
        &self,
        state: &ViewState,
        original: &Clip,
        spec: &AudioClipBodySpec<'_>,
    ) -> Option<Div> {
        let visible = &spec.visible;
        let viewport = self.visible_viewport(state.timeline_frames);
        let mut body = div().absolute().inset_0();
        for tile in crate::editor::waveform_detail_cache::arrangement_tiles(
            state,
            original,
            visible.clone(),
            viewport.length,
        ) {
            let start = tile.start.max(visible.start);
            let end = tile.end.min(visible.end);
            let (waveform, mapping) =
                self.resolve_audio_waveform_source(state, spec.clip, start, end)?;
            let canvas = crate::editor::waveform::timeline_waveform_view_cached_transient(
                waveform,
                mapping,
                start..end,
                std::rc::Rc::clone(&self.timeline_caches.waveform_geometry_cache),
                spec.grid,
                spec.ink,
                true,
            );
            if start == visible.start && end == visible.end {
                return Some(canvas);
            }
            body = body.child(crate::editor::waveform::waveform_part(
                visible,
                &(start..end),
                canvas,
            ));
        }
        Some(body)
    }

    /// Keep a clip's accepted waveform on screen while an edge is dragged and no
    /// preview can project the new shape. A trim never moves audio in time, so
    /// every part the clip still covers is right; a revealed part stays empty
    /// until the edit is accepted.
    pub(in crate::editor::tracks) fn trimmed_accepted_waveform(
        &self,
        state: &ViewState,
        original: &Clip,
        preview: AudioClipBodySpec<'_>,
    ) -> Option<Div> {
        let visible = preview.visible;
        let start = visible.start.max(original.start());
        let end = visible
            .end
            .min(original.start().checked_add(original.duration())?);
        if start >= end {
            return None;
        }
        let (waveform, mapping) =
            self.resolve_audio_waveform_source(state, original, start, end)?;
        let canvas = crate::editor::waveform::timeline_waveform_view_cached(
            waveform,
            mapping,
            start,
            end,
            std::rc::Rc::clone(&self.timeline_caches.waveform_geometry_cache),
            preview.grid,
            preview.ink,
        );
        let body = div()
            .absolute()
            .inset_0()
            .child(crate::editor::waveform::waveform_part(
                &visible,
                &(start..end),
                canvas,
            ));
        Some(crate::editor::waveform::clip_waveform_activity(
            body,
            preview.clip.active(),
        ))
    }

    pub(in crate::editor::tracks) fn audio_clip_body(
        &self,
        theme: impl theme::ThemeSource,
        state: &ViewState,
        spec: AudioClipBodySpec<'_>,
    ) -> Div {
        let AudioClipBodySpec {
            clip,
            ref visible,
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
            if self.displaying_audio_slide(clip.id())
                && let Some(body) = self.slide_waveform_body(state, original, &spec)
            {
                return crate::editor::waveform::clip_waveform_activity(
                    body,
                    self.displayed_clip_active(clip.id(), clip.active()),
                );
            }
            return crate::editor::waveform::preview_waveform_view_cached(
                &state.project,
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
                    visible_start..visible_end,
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
}
