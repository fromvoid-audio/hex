//! Command–Option drags move material under the pointer. The clip editor owns
//! the play-start command, live audition and released preview.
use super::{AudioEdit, EditorView, MidiEdit, Preview, SourceValues};
use crate::editor::{EditorMode, track_lane_canvas::LaneHitZone, viewport::Viewport};
use gpui::{
    Context, CursorStyle, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Window,
};
use hex_project::{
    AudioViewProjection, AudioViewResizeOperation, BeatTime, ClipId, MidiViewResizeOperation,
    Project, TrackId,
};
use hex_session::service::{ArrangementPlayStartAudition, PlayStartEdit};

#[derive(Clone, Copy, PartialEq)]
struct Press {
    generation: u64,
    revision: u64,
    clip: ClipId,
    track: TrackId,
    viewport: Viewport,
    width: f32,
    x: f32,
}

pub(super) struct Slide {
    press: Press,
    preview: Option<Preview>,
}

impl Press {
    fn is_held(self, view: &EditorView) -> bool {
        view.audio_detail
            .clip_loop
            .slide
            .as_ref()
            .is_some_and(|slide| slide.press == self)
    }

    fn current(self, view: &EditorView) -> bool {
        self.width.is_finite()
            && self.width > 0.0
            && self.x.is_finite()
            && view.mode == EditorMode::Arrangement
            && view.project_generation == self.generation
            && view.state.as_ref().is_some_and(|s| {
                s.revision == self.revision
                    && view.visible_viewport(s.timeline_frames) == self.viewport
            })
            && view
                .timeline_caches
                .drag_lanes
                .get(&self.track)
                .is_some_and(|lane| lane.width == self.width)
            && !view.edit_pending()
            && !view.is_clip_locked_by_bounce(self.clip)
    }

    fn preview(self, project: &Project, x: f32) -> Option<Preview> {
        // Pulling the material left advances the source under the fixed left edge.
        let delta = ((f64::from(self.x) - f64::from(x)) * self.viewport.length as f64
            / f64::from(self.width))
        .clamp(-(u64::MAX as f64), u64::MAX as f64)
        .round() as i128;
        if delta == 0 {
            return None;
        }
        let tempo = project.tempo_map();
        if let Some(clip) = project.clip(self.clip) {
            let root = clip.audio_event_root();
            let start = AudioViewProjection::new(clip, tempo)
                .ok()?
                .play_start_position()
                .ok()??;
            let anchor = root.root_frame_at(start, tempo).ok()?;
            let last = root
                .root_frame_at(root.clip_end_position(), tempo)
                .ok()?
                .checked_sub(1)?;
            let frame = (i128::from(anchor) + delta).clamp(0, i128::from(last)) as u64;
            if frame == anchor {
                return None;
            }
            let position = root
                .root_position_at(frame, tempo)
                .ok()?
                .min(root.clip_end_position().checked_sub(1)?);
            let operation = AudioViewResizeOperation::PlayStart { position };
            let preview = hex_project::preview_audio_view_resize(
                clip,
                tempo,
                project.asset(clip.asset())?.playback_frames(),
                operation,
            )
            .ok()?;
            return Some(Preview::Audio {
                clip: preview,
                edit: AudioEdit::Resize(operation),
            });
        }
        let clip = project.midi_clip(self.clip)?;

        let anchor = tempo.beat_to_frame(clip.start()).ok()?;
        let later = anchor.checked_add(u64::try_from(delta.unsigned_abs()).ok()?)?;
        let beats = tempo
            .frame_to_beat(later)
            .ok()?
            .raw()
            .checked_sub(tempo.frame_to_beat(anchor).ok()?.raw())?;
        let values = SourceValues::from_clip(clip);
        let end = if values.looping {
            values.loop_end
        } else {
            values.clip_end
        };
        let raw = (i128::from(values.source_start) + delta.signum() * i128::from(beats))
            .clamp(0, i128::from(end.checked_sub(1)?)) as u64;
        if raw == values.source_start {
            return None;
        }
        let source_start = BeatTime::from_raw(raw);
        let preview = clip.with_play_start(source_start).ok()?;
        Some(Preview::Midi {
            values: SourceValues::from_clip(&preview),
            clip: Some(preview),
            edit: MidiEdit::Resize(MidiViewResizeOperation::PlayStart { source_start }),
        })
    }
}

impl EditorView {
    pub(super) fn slide_preview(&self) -> Option<&Preview> {
        let slide = self.audio_detail.clip_loop.slide.as_ref()?;
        slide.press.current(self).then_some(slide.preview.as_ref()?)
    }

    pub(in crate::editor) fn sliding_clip(&self) -> Option<ClipId> {
        self.audio_detail
            .clip_loop
            .slide
            .as_ref()
            .map(|s| s.press.clip)
    }

    pub(super) fn slide_audition(&self) -> Option<ArrangementPlayStartAudition> {
        let slide = self.audio_detail.clip_loop.slide.as_ref()?;
        let press = slide.press;
        if !press.current(self) {
            return None;
        }
        let clip = press.clip;
        let edit = match slide.preview.as_ref()? {
            Preview::Audio {
                edit: AudioEdit::Resize(AudioViewResizeOperation::PlayStart { position }),
                ..
            } => PlayStartEdit::Audio {
                clip,
                position: *position,
            },
            Preview::Midi {
                edit: MidiEdit::Resize(MidiViewResizeOperation::PlayStart { source_start }),
                ..
            } => PlayStartEdit::MidiRegion {
                clip,
                source_start: *source_start,
            },
            _ => return None,
        };
        Some(ArrangementPlayStartAudition {
            context: hex_engine::AudioSourceContext {
                project_generation: press.generation,
                editor_revision: press.revision,
            },
            edit,
        })
    }

    pub(in crate::editor) fn cancel_clip_slide(&mut self) -> bool {
        if self.audio_detail.clip_loop.slide.take().is_none() {
            return false;
        }
        self.sync_held_play_start_audition();
        true
    }

    fn update_clip_slide(&mut self, press: Press, x: f32, released: bool) {
        if !x.is_finite() || !press.current(self) {
            self.cancel_clip_slide();
            return;
        }
        let preview = self
            .state
            .as_ref()
            .and_then(|state| press.preview(&state.project, x));
        if !released {
            self.audio_detail.clip_loop.slide = Some(Slide { press, preview });
            self.sync_held_play_start_audition();
            return;
        }
        self.audio_detail.clip_loop.slide = None;
        let Some(preview) = preview else {
            self.sync_held_play_start_audition();
            return;
        };
        self.finish_held_play_start_audition();
        match preview {
            Preview::Audio { edit, .. } => self.commit_audio_loop_edit(press.clip, edit),
            Preview::Midi { values, .. } => self.commit_midi_clip_loop(press.clip, values),
        }
        self.settle_released_play_start_audition(press.clip);
    }

    pub(in crate::editor) fn begin_clip_slide(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let x = f32::from(event.position.x);
        let y = f32::from(event.position.y);
        let Some((track, lane)) = self.visible_lane_at(x, y) else {
            return false;
        };
        let Some(state) = self.state.as_ref() else {
            return false;
        };
        let viewport = self.visible_viewport(state.timeline_frames);
        let Some(hit) =
            self.hit_test_lane_clip(track, event.position, viewport, window.scale_factor())
        else {
            return false;
        };
        if !matches!(
            hit.zone,
            LaneHitZone::Header | LaneHitZone::MoveSurface | LaneHitZone::Body
        ) {
            return false;
        }
        let press = Press {
            clip: hit.clip_id,
            track,
            generation: self.project_generation,
            revision: state.revision,
            viewport,
            width: lane.width,
            x,
        };
        if self.interaction.time_selection_key_held {
            return false;
        }
        if !self.drag_available()
            || cx.has_active_drag()
            || self.audio_pub.recovery.generation().is_some()
            || !press.current(self)
            || self.audio_detail.clip_loop.has_pending()
        {
            return true;
        }
        if state
            .project
            .midi_clip(press.clip)
            .is_some_and(|c| c.content_view().is_some())
        {
            self.error = Some("cannot slide reversed midi clips".into());
            cx.notify();
            return true;
        }
        let owner = cx.entity().downgrade();
        let cancelled = owner.clone();
        self.focus.focus(window);
        if window.capture_pointer(
            cx.entity_id(),
            MouseButton::Left,
            CursorStyle::ResizeLeftRight,
            move |event, window, cx| {
                let up = event
                    .downcast_ref::<MouseUpEvent>()
                    .filter(|e| e.button == MouseButton::Left);
                let Some(x) = event
                    .downcast_ref::<MouseMoveEvent>()
                    .map(|e| e.position.x)
                    .or_else(|| up.map(|e| e.position.x))
                else {
                    return;
                };
                let _ = owner.update(cx, |view, cx| {
                    if press.is_held(view) {
                        if view.focus.is_focused(window) {
                            view.update_clip_slide(press, f32::from(x), up.is_some());
                        } else {
                            view.cancel_clip_slide();
                        }
                        cx.notify();
                    }
                });
            },
            move |_, cx| {
                let _ = cancelled.update(cx, |view, cx| {
                    if press.is_held(view) && view.cancel_clip_slide() {
                        cx.notify();
                    }
                });
            },
            cx,
        ) {
            self.audio_detail.clip_loop.slide = Some(Slide {
                press,
                preview: None,
            });
            cx.notify();
        }
        true
    }
}
