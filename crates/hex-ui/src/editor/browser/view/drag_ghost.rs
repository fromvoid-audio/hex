//! Floating drag ghost preview for browser audio file/sample drags.
use super::super::*;

impl EditorView {
    pub(in crate::editor) fn floating_browser_audio_drag_ghost(
        &self,
        theme: impl theme::ThemeSource,
        scale: f32,
    ) -> Option<Div> {
        let active_theme = theme.active_theme();
        let payload = self
            .browser
            .active_audio_drag
            .as_ref()
            .filter(|drag| self.browser_audio_drag_is_current(drag))?;
        if let Some(drag::BrowserDropDestination::NewTrack {
            before_track: None,
            start,
        }) = payload.destination.get()
        {
            let state = self.state.as_ref()?;
            let body = self.timeline_caches.arrangement_bounds?;
            let viewport = self.visible_viewport(state.timeline_frames);
            let timeline_width = body.width - self.track_header_width();
            if !timeline_width.is_finite() || timeline_width <= 0.0 || viewport.length == 0 {
                return None;
            }
            let Some(end) = payload
                .waveform_slot
                .metadata()
                .as_ref()
                .filter(|metadata| metadata.sample_rate == state.project.sample_rate())
                .and_then(|metadata| start.checked_add(metadata.playback_frames))
            else {
                let left = body.left
                    + ((start.saturating_sub(viewport.start).min(viewport.length)) as f64
                        / viewport.length as f64
                        * f64::from(timeline_width)) as f32;
                let top = if state.project.tracks().is_empty() {
                    body.top
                } else {
                    payload.insertion_line_y.get().unwrap_or(body.top) + 1.0
                };
                let height = (body.top + body.height - top).clamp(0.0, 44.0);
                if height <= 0.0 {
                    return None;
                }
                return Some(browser_audio_drag_ghost(
                    active_theme,
                    payload,
                    BrowserGhostGeometry {
                        left,
                        top,
                        width: 3.0,
                        height,
                        scale,
                    },
                    BrowserGhostDecor {
                        selector: "browser-audio-append-preview",
                        notched: false,
                        grid: None,
                        waveform_visual: None,
                    },
                ));
            };
            let visible_start = start.max(viewport.start);
            let visible_end = end.min(viewport.end()?);
            if visible_start >= visible_end {
                return None;
            }
            let left = body.left
                + ((visible_start - viewport.start) as f64 / viewport.length as f64
                    * f64::from(timeline_width)) as f32;
            let width = (visible_end - visible_start) as f64 / viewport.length as f64
                * f64::from(timeline_width);
            let top = if state.project.tracks().is_empty() {
                body.top
            } else {
                payload.insertion_line_y.get().unwrap_or(body.top) + 1.0
            };
            let height = (body.top + body.height - top).clamp(0.0, 44.0);
            if height <= 0.0 {
                return None;
            }
            return Some(browser_audio_drag_ghost(
                active_theme,
                payload,
                BrowserGhostGeometry {
                    left,
                    top,
                    width: width as f32,
                    height,
                    scale,
                },
                BrowserGhostDecor {
                    selector: "browser-audio-append-preview",
                    notched: visible_end == end,
                    grid: Some((
                        crate::editor::musical_time::grid_lines(
                            &state.project,
                            viewport,
                            timeline_width,
                            self.timeline_nav.snap_grid,
                        ),
                        visible_start,
                        visible_end,
                    )),
                    waveform_visual: payload
                        .waveform_slot
                        .metadata()
                        .as_ref()
                        .filter(|metadata| metadata.sample_rate == state.project.sample_rate())
                        .map(|metadata| {
                            crate::editor::waveform::waveform_source_segment_view_cached(
                                Arc::clone(&metadata.waveform),
                                start,
                                visible_start,
                                visible_end,
                                std::rc::Rc::clone(&self.timeline_caches.waveform_geometry_cache),
                                active_theme.color(crate::theme::PaletteRole::Waveform),
                            )
                        }),
                },
            ));
        }
        if payload.lane_hovered.get() {
            return Some(
                div()
                    .debug_selector(|| "browser-audio-floating-preview-hidden".to_owned())
                    .absolute()
                    .left_0()
                    .top_0()
                    .w(px(0.0))
                    .h(px(0.0)),
            );
        }
        let (pointer_x, pointer_y) = payload.last_pointer.get()?;
        let (left, top) = browser_audio_drag_ghost_position((pointer_x, pointer_y));
        Some(browser_audio_drag_ghost(
            active_theme,
            payload,
            BrowserGhostGeometry {
                left,
                top,
                width: 184.0,
                height: 36.0,
                scale,
            },
            BrowserGhostDecor {
                selector: "browser-audio-floating-preview",
                notched: true,
                grid: None,
                waveform_visual: None,
            },
        ))
    }
}
