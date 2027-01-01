//! Display windows have signed origins; only their visible intersections reach
//! unsigned source reads. Root and project frame clocks remain explicit here.
use super::*;

impl EditorView {
    /// Resolve a source selection to one placed span. A retained child or a
    /// range crossing a repeat seam cannot safely replace its parent audio.
    pub(super) fn placed_event_range(
        &self,
        id: ClipId,
        start: u64,
        end: u64,
    ) -> Option<hex_project::TimeRange> {
        if self.audio_detail.event.source_view
            || !self.audio_detail.event.retained_ancestors.is_empty()
        {
            return None;
        }
        let project = &self.state.as_ref()?.project;
        let clip = project.editable_audio_clip(id)?;
        let track = project
            .tracks()
            .iter()
            .find(|row| row.clips().iter().any(|c| c.id() == id))?;
        let projection = hex_project::AudioViewProjection::new(clip, project.tempo_map()).ok()?;
        let offset = projection.root_origin() - projection.base_reference_start();
        let a = u64::try_from(offset + i128::from(start)).ok()?;
        let b = u64::try_from(offset + i128::from(end)).ok()?;
        let (a, b) = match projection.content_window() {
            Some(window) if window.reversed => {
                (window.end.checked_sub(b)?, window.end.checked_sub(a)?)
            }
            Some(window) => (a.checked_sub(window.start)?, b.checked_sub(window.start)?),
            None => (a, b),
        };
        let first = projection.frame_at_elapsed(a).ok()?;
        let last = projection.frame_at_elapsed(b).ok()?;
        let (left, right) = projection.outer_frame_bounds();
        if first < left || last > right || first >= last {
            return None;
        }
        // Verify the inverse in sample frames, allowing beat quantization
        // only when it projects back to exactly the same samples.
        let [Some(read), None] = projection.root_ranges_for_frames(first..last).ok()? else {
            return None;
        };
        let root = clip.audio_event_root();
        let frame = |position| root.root_frame_at(position, project.tempo_map()).ok();
        if frame(read.start)? != frame(start)? || frame(read.end)? != frame(end)? {
            return None;
        }
        hex_project::TimeRange::new(vec![track.id()], first, last).ok()
    }

    pub(in crate::editor) fn event_frame_window(
        &self,
        root: &AudioClipEdit,
    ) -> SignedFrameViewport {
        let Some(state) = &self.state else {
            return Viewport::fit(0).into();
        };
        let tempo = state.project.tempo_map();
        let first = root
            .root_frame_at(editor_bounds(root).0, tempo)
            .unwrap_or(0);
        let end = root
            .root_frame_at(editor_bounds(root).1, tempo)
            .unwrap_or(first);
        let view = self.audio_detail.event.viewport.unwrap_or(Viewport {
            start: 0,
            length: end.saturating_sub(first),
        });
        SignedFrameViewport {
            start: i128::from(view.start)
                - i128::from(if self.audio_detail.event.viewport.is_some() {
                    self.audio_detail.event.negative_pan
                } else {
                    0
                }),
            length: view.length,
        }
        .bounded(
            -i128::from(u64::MAX),
            i128::from(self.event_navigation_limit(root)),
        )
        .unwrap_or(SignedFrameViewport {
            start: 0,
            length: 0,
        })
    }
    // Compatibility query for existing positive-camera callers. Geometry uses
    // the complete signed window, never this positive half on its own.
    pub(in crate::editor) fn event_viewport(&self, root: &AudioClipEdit) -> Viewport {
        let window = self.event_frame_window(root);
        Viewport {
            start: u64::try_from(window.start.max(0)).unwrap_or(u64::MAX),
            length: window.length,
        }
    }
    pub(in crate::editor) fn event_root_window(
        &self,
        root: &AudioClipEdit,
    ) -> Option<SignedFrameViewport> {
        let first = root
            .root_frame_at(
                editor_bounds(root).0,
                self.state.as_ref()?.project.tempo_map(),
            )
            .ok()?;
        self.event_frame_window(root).shifted(i128::from(first))
    }
    pub(in crate::editor) fn event_project_window(
        &self,
        root: &AudioClipEdit,
    ) -> Option<SignedFrameViewport> {
        self.event_frame_window(root)
            .shifted(self.event_project_frame(root, editor_bounds(root).0)?)
    }

    /// Root zero stays at clip.start() even when playback skips source material.
    fn event_project_frame(&self, root: &AudioClipEdit, position: u64) -> Option<i128> {
        let state = self.state.as_ref()?;
        let clip = state.project.editable_audio_clip(self.detail_clip_id()?)?;
        let tempo = state.project.tempo_map();
        let frame = root.root_frame_at(position, tempo).ok()?;
        Some(i128::from(clip.start()) + i128::from(frame))
    }

    pub(in crate::editor) fn audio_editor_cursor_play_start(&self) -> Option<u64> {
        if self.audio_detail.event.source_view
            || !self.audio_detail.event.retained_ancestors.is_empty()
            || !self.event_context_current()
        {
            return None;
        }
        let (_, root, _) = self.event_context()?;
        let state = self.state.as_ref()?;
        let clip = state.project.editable_audio_clip(self.detail_clip_id()?)?;
        let tempo = state.project.tempo_map();
        let origin = root
            .root_frame_at(event_playback_origin(clip, &root, tempo), tempo)
            .ok()?;
        let frame = self.event_project_frame(&root, self.audio_detail.event.cursor)?;
        u64::try_from(frame - i128::from(origin)).ok()
    }

    pub(super) fn event_pointer_position(&self, x: f32, platform: bool) -> Option<u64> {
        if let Some(map) = self.audio_detail.event.inline_drag() {
            return map.position(self, x, platform);
        }
        let (_, root, _) = self.event_context()?;
        let state = self.state.as_ref()?;
        let window = self.event_project_window(&root)?;
        let (frame, width) = self.event_pointer_frame(window, x)?;
        let snapped = self
            .audio_detail
            .event
            .grid
            .with_platform_modifier(platform)
            .snap_signed_frame(&state.project, frame, window, width)?;
        self.event_position_from_signed_project_frame(&root, snapped)
    }
    /// Selection can clamp to the content edge. Hit testing must leave blank
    /// space blank so an invisible event at the first frame cannot be grabbed.
    pub(super) fn event_hit_position(&self, root: &AudioClipEdit, x: f32) -> Option<u64> {
        let tempo = self.state.as_ref()?.project.tempo_map();
        let (first, end) = content_bounds(root);
        let first = i128::from(root.root_frame_at(first, tempo).ok()?);
        let end = i128::from(root.root_frame_at(end, tempo).ok()?);
        let (frame, _) = self.event_pointer_frame(self.event_root_window(root)?, x)?;
        if !(first..end).contains(&frame) {
            return None;
        }
        root.root_position_at(u64::try_from(frame).ok()?, tempo)
            .ok()
    }

    pub(super) fn event_pointer_frame(
        &self,
        window: SignedFrameViewport,
        x: f32,
    ) -> Option<(i128, f32)> {
        let bounds = self.audio_detail.event.bounds?;
        let width = f32::from(bounds.size.width);
        if !x.is_finite() || !width.is_finite() || width <= 0.0 {
            return None;
        }
        let fraction = ((x - f32::from(bounds.origin.x)) / width).clamp(0.0, 1.0);
        let frame = window
            .start
            .checked_add((f64::from(fraction) * window.length as f64).round() as i128)?;
        Some((frame, width))
    }

    pub(super) fn event_position_from_signed_project_frame(
        &self,
        root: &AudioClipEdit,
        frame: i128,
    ) -> Option<u64> {
        let state = self.state.as_ref()?;
        let tempo = state.project.tempo_map();
        let clip = state.project.editable_audio_clip(self.detail_clip_id()?)?;
        let (a, b) = content_bounds(root);
        let first = root.root_frame_at(a, tempo).ok()?;
        let end = root.root_frame_at(b, tempo).ok()?;
        let root_frame = frame
            .checked_sub(i128::from(clip.start()))?
            .clamp(i128::from(first), i128::from(end));
        root.root_position_at(u64::try_from(root_frame).ok()?, tempo)
            .ok()
    }
    pub(super) fn event_snap_position(&self, position: u64, platform: bool) -> Option<u64> {
        if let Some(map) = self.audio_detail.event.inline_drag() {
            return map.snap(self, position, platform);
        }
        let (_, root, _) = self.event_context()?;
        let state = self.state.as_ref()?;
        let project_frame = self.event_project_frame(&root, position)?;
        let snapped = self
            .audio_detail
            .event
            .grid
            .with_platform_modifier(platform)
            .snap_signed_frame(
                &state.project,
                project_frame,
                self.event_project_window(&root)?,
                f32::from(self.audio_detail.event.bounds?.size.width),
            )?;
        self.event_position_from_signed_project_frame(&root, snapped)
    }
    pub(in crate::editor) fn store_event_camera(&mut self, window: SignedFrameViewport) -> bool {
        let Some((_, root, _)) = self.event_context() else {
            return false;
        };
        let Some(window) = window.bounded(
            -i128::from(u64::MAX),
            i128::from(self.event_navigation_limit(&root)),
        ) else {
            return false;
        };
        let (Ok(start), Ok(negative)) = (
            u64::try_from(window.start.max(0)),
            u64::try_from((-window.start).max(0)),
        ) else {
            return false;
        };
        self.audio_detail.event.viewport = Some(Viewport {
            start,
            length: window.length,
        });
        self.audio_detail.event.negative_pan = negative;
        true
    }

    /// Bounding original-asset source span visible in the Audio Event Editor
    /// for a peak-only file-backed clip without prepared PCM. Returns
    /// `(src_start, src_end, viewport_frames)` when within the detail budget.
    pub(in crate::editor) fn audio_event_visible_source_span(
        &self,
        state: &crate::editor::ViewState,
        clip: &hex_project::Clip,
        waveform: &hex_session::CachedWaveform,
        identity: hex_session::WaveformDetailIdentity,
    ) -> Option<(u64, u64, u64)> {
        let root = clip.audio_event_root();
        let root_window = self.event_root_window(&root)?;
        let editor = &self.audio_detail.event;
        if let Some(placement) = editor
            .pending
            .as_ref()
            .filter(|p| p.owner == (clip.id(), self.project_generation))
            .and_then(|p| p.placement.as_deref())
            .or_else(|| editor.gesture.as_ref()?.placement.as_deref())
            && let Some((a, b)) = placement.slide_detail_span(identity, root_window)
        {
            return Some((a, b, root_window.length));
        }
        if state.audio_clip_waveforms.contains_key(&clip.id())
            || waveform.bounded_samples(0..1, 1).is_some()
        {
            return None;
        }
        if !matches!(root.domain.clock, hex_project::AudioDomainClock::Frames(_)) {
            return None;
        }
        let events = clip.editable_audio_events_view().ok()?;
        if !events.sources.is_empty() {
            return None;
        }
        let tempo = state.project.tempo_map();
        let local = self.event_frame_window(&root);
        let first = root.root_frame_at(editor_bounds(&root).0, tempo).ok()?;
        let bounds_content = content_bounds(&root);
        let (src_start, src_end) = visible_event_source_span(
            &state.project,
            clip,
            EventSpanView {
                root: &root,
                events: &events,
                root_window,
                first,
                bounds_content,
            },
            waveform,
        )?;
        Some((src_start, src_end, local.length))
    }
}

#[derive(Clone, Copy)]
pub(super) struct EventSpanView<'a> {
    pub(super) root: &'a AudioClipEdit,
    pub(super) events: &'a hex_project::AudioEvents,
    pub(super) root_window: SignedFrameViewport,
    pub(super) first: u64,
    pub(super) bounds_content: (u64, u64),
}

pub(super) fn visible_event_source_span(
    project: &hex_project::Project,
    clip: &hex_project::Clip,
    view: EventSpanView<'_>,
    waveform: &hex_session::CachedWaveform,
) -> Option<(u64, u64)> {
    let EventSpanView {
        root,
        events,
        root_window,
        first,
        bounds_content,
    } = view;
    if !matches!(root.domain.clock, hex_project::AudioDomainClock::Frames(_))
        || !events.sources.is_empty()
    {
        return None;
    }
    let tempo = project.tempo_map();
    let mut bounds: Option<(u64, u64)> = None;
    for event in &events.events {
        let raw_a = event.start.max(bounds_content.0);
        let raw_b = event.end.min(bounds_content.1);
        if raw_a >= raw_b {
            continue;
        }
        let start = root.root_frame_at(raw_a, tempo).ok()?;
        let end = root.root_frame_at(raw_b, tempo).ok()?;
        let Some((visible_start, visible_end)) = root_window.intersect(start, end) else {
            continue;
        };
        let span = if clip.audio_edit().is_none() {
            let source_frame = clip
                .start()
                .checked_add(start.saturating_sub(first))?
                .checked_add(visible_start - start)?;
            let end_frame = source_frame.checked_add(visible_end - visible_start)?;
            crate::editor::waveform_source::visible_clip_source_span(
                clip,
                clip.start(),
                source_frame..end_frame,
                waveform.source_frames(),
            )
        } else {
            let visible = crate::editor::waveform_frame::event_source_window(
                *event,
                visible_start..visible_end,
            )?;
            crate::editor::waveform_frame::visible_source_span(
                project,
                clip,
                Some(events),
                visible,
                crate::editor::waveform_frame::Clock::Event(event.id),
            )
        };
        if let Some((a, b)) = span {
            bounds = Some(match bounds {
                Some((min_start, max_end)) => (min_start.min(a), max_end.max(b)),
                None => (a, b),
            });
        }
    }
    let (start, end) = bounds?;
    let span = end.checked_sub(start)?;
    (span > 0 && span <= hex_session::MAX_WAVEFORM_DETAIL_WINDOW_FRAMES as u64)
        .then_some((start, end))
}
