//! Draw a detached library clip in the open song's clock and painted lane.
use super::*;
use crate::editor::{
    clip_name, midi_loop_notes, musical_time, tracks, waveform, waveform_geometry::WaveformMapping,
};
use hex_project::ClipGroupContent;

impl EditorView {
    pub(in crate::editor) fn library_clip_preview(
        &self,
        theme: theme::ActiveTheme,
        scale: f32,
    ) -> Option<Div> {
        let hover = &self
            .browser
            .saved_clip
            .as_ref()
            .filter(|drag| self.library_drag_current(drag))?
            .hover;
        let target = hover.target.get()?;
        let loaded = hover.loaded.borrow();
        let (source, preview) = loaded.as_ref()?;
        let state = self.state.as_ref()?;
        let project = &state.project;
        let timeline = self.painted_arrangement_timeline()?;
        let viewport = self.visible_viewport(state.timeline_frames);
        let (top, height, color) = if let Some(line) = target.line {
            let top = if project.tracks().is_empty() {
                timeline.top
            } else {
                line + 1.
            };
            (top, tracks::TRACK_ROW_HEIGHT, preview.color)
        } else {
            let track = project.track(target.existing?).filter(|t| !t.is_frozen())?;
            let lane = self.painted_track_drop_lane(track.id())?;
            (lane.top, lane.height, track.color())
        };
        let bottom = (top + height).min(timeline.top + timeline.height);
        let top = top.max(timeline.top);
        let height = bottom - top;
        if height <= 0. {
            return None;
        }
        let placed = preview
            .content
            .at_library_beat(target.beat, project.tempo_map())
            .ok()?;
        let (position, name, flavor, active) = match &placed {
            ClipGroupContent::Audio(c) => (
                drag::ClipPosition::Audio {
                    start: c.start(),
                    duration: c.duration(),
                },
                c.name(),
                c.flavor(),
                c.active(),
            ),
            ClipGroupContent::Midi(c) => (
                drag::ClipPosition::Midi {
                    start: c.start(),
                    length: c.length(),
                },
                c.name(),
                c.flavor(),
                c.active(),
            ),
        };
        let span = drag::preview_for(project, target.existing.unwrap_or(source.id()), position)?;
        let start = span.start_frame.max(viewport.start);
        let end = span.end_frame.min(viewport.end()?);
        if start >= end {
            return None;
        }
        let pixels = |frames: u64| {
            (frames as f64 / viewport.length as f64 * f64::from(timeline.width)) as f32
        };
        let left = timeline.left + pixels(start - viewport.start);
        let width = pixels(end - start);
        let fill = theme::clip_activity_fill(theme, color, flavor, false, active);
        let cache = &self.timeline_caches.waveform_geometry_cache;
        let mut content = div().absolute().inset_0().overflow_hidden();
        if height > crate::editor::track_layout::HEADER_ONLY_HEIGHT {
            let body = match &placed {
                ClipGroupContent::Audio(clip) => preview.waveform.as_ref().map(|wave| {
                    let mapping = if clip.audio_edit().is_some() {
                        WaveformMapping::Prepared {
                            timeline_origin: clip.start(),
                            root_offset: 0,
                            gain: clip.gain(),
                        }
                    } else {
                        WaveformMapping::Clip {
                            clip: clip.clone(),
                            timeline_origin: clip.start(),
                            gain: None,
                            fade: Some(clip.retained_fade()),
                            fade_bounds: None,
                        }
                    };
                    waveform::timeline_waveform_view_cached(
                        Arc::clone(wave),
                        mapping,
                        start,
                        end,
                        Rc::clone(cache),
                        None,
                        theme::waveform_ink_for_fill(fill),
                    )
                }),
                ClipGroupContent::Midi(clip) => {
                    let merge = midi_loop_notes::merge_frames(end - start, width, scale);
                    let notes =
                        midi_loop_notes::visible_notes(project, clip, start, end, merge).ok()?;
                    let shapes = notes
                        .intervals
                        .into_iter()
                        .filter_map(|(a, b, row)| row.shape(a, b, start, end));
                    Some(
                        tracks::midi_note_canvas(
                            || "library-clip-notes".into(),
                            shapes,
                            notes.fit,
                            midi_loop_notes::NoteInks::new(theme, fill, active),
                            None,
                        )
                        .0,
                    )
                }
            };
            content = content.children(body.map(|d| {
                let body =
                    tracks::clip_waveform_body(d.opacity(theme::clip_detail_opacity(active)));
                if matches!(placed, ClipGroupContent::Audio(_)) {
                    body.debug_selector(|| "library-clip-waveform".into())
                } else {
                    body
                }
            }));
        }
        let border = hex_widgets::rectangle_border_width(width) > 0.;
        content = content.child(clip_name::passive_name_header(
            theme, name, fill, active, border,
        ));
        Some(tracks::clip_ghost_surface(
            theme,
            tracks::ClipGhostGeometry {
                left,
                top,
                width,
                height,
                scale,
            },
            tracks::ClipGhostDecor {
                active,
                fill,
                notched: end == span.end_frame,
                selector: "library-clip-preview",
                grid: Some((
                    musical_time::grid_lines(
                        project,
                        viewport,
                        timeline.width,
                        self.timeline_nav.snap_grid,
                    ),
                    start,
                    end,
                )),
            },
            content,
        ))
    }
}
