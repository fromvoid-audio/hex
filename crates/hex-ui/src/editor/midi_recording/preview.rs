//! Live MIDI recording previews in the time domain of the capture route.
use super::*;
use hex_engine::midi_capture::MidiCaptureRoute;

impl LiveMidiRecordingPreview<'_> {
    /// The piano roll shows source beats. Recording targets an active
    /// forward one-shot and the live overlay shows its unquantized timing.
    pub(in crate::editor) fn piano_notes(
        &self,
        clip: &hex_project::MidiClip,
        tempo: &hex_project::TempoMap,
        pitches: crate::editor::PitchViewport,
        visible: std::ops::Range<i128>,
    ) -> Vec<(hex_project::MidiNoteInsert, bool)> {
        let timeline = clip.start().raw();
        let Some(origin) = clip
            .source_start()
            .raw()
            .checked_add(clip.playback_offset().raw())
        else {
            return Vec::new();
        };
        if visible.is_empty() || visible.end <= i128::from(origin) {
            return Vec::new();
        }
        // Cull in frame space, where thousands of earlier notes cost only
        // a comparison. Keep both rounded boundary frames for the exact
        // source-beat intersection below.
        let frame_at = |source: i128| {
            let relative = u64::try_from(source).ok()?.checked_sub(origin)?;
            let at = hex_project::BeatTime::from_raw(timeline.checked_add(relative)?);
            tempo.beat_to_frame(at).ok()
        };
        let first_visible = frame_at(visible.start).unwrap_or(0);
        let last_visible = frame_at(visible.end).unwrap_or(u64::MAX);
        let position = |frame| {
            let beat = tempo.frame_to_beat(frame).ok()?;
            origin.checked_add(beat.raw().saturating_sub(timeline))
        };
        self.notes()
            .filter_map(|(first, last, pitch, held)| {
                if last < first_visible || first > last_visible {
                    return None;
                }
                pitches.note_top(pitch)?;
                let start = position(first)?;
                if i128::from(start) >= visible.end {
                    return None;
                }
                let end = position(last)?;
                if end <= start || i128::from(end) <= visible.start {
                    return None;
                }
                Some((
                    hex_project::MidiNoteInsert {
                        active: true,
                        start: hex_project::BeatTime::from_raw(start),
                        duration: hex_project::BeatTime::from_raw(end - start),
                        pitch,
                        channel: 0,
                        velocity: 100,
                    },
                    held,
                ))
            })
            .collect()
    }

    /// (start, end, pitch, held) in capture frames. Keep the held
    /// cursor independent of completed notes from earlier loop passes.
    pub(in crate::editor) fn notes(&self) -> impl Iterator<Item = (u64, u64, u8, bool)> + '_ {
        self.display_notes(None)
    }

    pub(in crate::editor) fn cell_notes(&self) -> impl Iterator<Item = (u64, u64, u8, bool)> + '_ {
        self.display_notes(self.overview)
    }

    fn display_gate(
        &self,
        first: u64,
        last: u64,
        pitch: u8,
        held: bool,
    ) -> Option<(u64, u64, u8, bool)> {
        if let Some(binding) = self.overdub {
            let (span, _) = binding.overdub_preview(first, last)?;
            Some((span.start, span.end, pitch, held))
        } else {
            Some((first, last, pitch, held))
        }
    }

    fn display_notes<'a>(
        &'a self,
        summary: Option<&'a super::overview::CellOverview>,
    ) -> impl Iterator<Item = (u64, u64, u8, bool)> + 'a {
        let exact = if summary.is_none() {
            self.completed
        } else {
            &[]
        };
        exact
            .iter()
            .filter_map(|note| {
                let end = note.end_frame.max(note.start_frame.saturating_add(1));
                self.display_gate(note.start_frame, end, note.pitch, false)
            })
            .chain(summary.into_iter().flat_map(|cache| cache.spans()))
            .chain(
                self.take
                    .into_iter()
                    .flat_map(|take| take.held_notes_at(self.cursor, self.performance))
                    .filter_map(|held| {
                        self.display_gate(held.start_frame, held.end_frame, held.pitch, true)
                    }),
            )
            .filter(|note| self.cell_start.is_none_or(|start| note.0 >= start))
    }
}

impl EditorView {
    fn preview_binding(&self) -> Option<&MidiTakeBinding> {
        let recorder = &self.midi_editor.recorder;
        if recorder.generation != self.project_generation
            || !matches!(
                recorder.mode,
                Mode::Capturing | Mode::Finishing | Mode::Ready | Mode::Committing
            )
        {
            return None;
        }
        recorder.binding.as_deref()
    }

    fn take_preview(&self, binding: &MidiTakeBinding) -> LiveMidiRecordingPreview<'_> {
        let status = self.audio_status();
        let performance = status.map(|s| s.performance_frame.load(Acquire));
        let position = match binding.capture_route() {
            MidiCaptureRoute::Arrangement => status.map(|s| s.position.load(Acquire)),
            MidiCaptureRoute::SessionMidi { .. } | MidiCaptureRoute::SessionCell { .. } => {
                performance
            }
        };
        let recorder = &self.midi_editor.recorder;
        let start_frame = recorder
            .take
            .as_ref()
            .map_or_else(|| binding.first_frame(), MidiTake::first_frame);
        let start_frame = recorder.cell_start.unwrap_or(start_frame);
        let mut live_end = recorder
            .stop_frame
            .or(position)
            .unwrap_or(start_frame)
            .max(start_frame);
        if !binding.is_open_ended() {
            live_end = live_end.min(
                recorder
                    .target
                    .map_or_else(|| binding.end_frame(), |t| t.capture.end_frame),
            );
        }
        let (completed, take) = if let Some(notes) = recorder.notes.as_deref() {
            (notes, None)
        } else if let Some(take) = recorder.take.as_ref() {
            (take.notes(), Some(take))
        } else {
            (&[][..], None)
        };
        LiveMidiRecordingPreview {
            clip: binding.clip(),
            start_frame,
            end_frame: live_end,
            completed,
            overview: recorder.overview.as_deref(),
            overdub: None,
            take,
            cursor: live_end,
            cell_start: recorder.cell_start,
            performance,
        }
    }

    /// Keep a stable scale while notes grow. New clips have no fixed end, so
    /// start with two seconds and zoom out only when the take fills the cell.
    pub(in crate::editor) fn live_midi_recording_preview_for_cell(
        &self,
        track: hex_project::TrackId,
        scene: hex_project::SceneId,
        clip: Option<hex_project::ClipId>,
    ) -> Option<(LiveMidiRecordingPreview<'_>, u64)> {
        let binding = self.preview_binding()?;
        match binding.capture_route() {
            MidiCaptureRoute::SessionCell { .. }
                if clip.is_none() && binding.new_session_cell() == Some((track, scene)) => {}
            MidiCaptureRoute::SessionMidi { clip: target, .. }
                if binding.track() == track && clip == Some(target) => {}
            _ => return None,
        }
        let mut preview = self.take_preview(binding);
        // Keep the take cursor on the continuous performance clock. Only
        // the tile folds the position and note spans onto the clip source.
        let visible_end = if let Some((cursor, limit)) =
            binding.overdub_preview(preview.cursor, preview.cursor)
        {
            preview.overdub = Some(binding);
            preview.start_frame = 0;
            preview.end_frame = cursor.start;
            limit
        } else if binding.is_open_ended() {
            let span = cell_preview_span(
                binding.sample_rate(),
                preview.end_frame.saturating_sub(preview.start_frame),
            );
            preview.start_frame.saturating_add(span)
        } else {
            binding.end_frame()
        };
        Some((preview, visible_end))
    }

    /// Arrangement lanes and the piano roll can contain notes from earlier loop passes.
    pub(super) fn live_midi_recording_preview(
        &self,
        matches: impl FnOnce(&MidiTakeBinding) -> bool,
    ) -> Option<LiveMidiRecordingPreview<'_>> {
        let binding = self.preview_binding()?;
        if !matches(binding) || !matches!(binding.capture_route(), MidiCaptureRoute::Arrangement) {
            return None;
        }
        let mut preview = self.take_preview(binding);
        let live_end = preview.end_frame;
        let end = preview
            .notes()
            .fold(live_end, |end, (_, n, _, _)| end.max(n));
        preview.end_frame = if binding.is_open_ended() {
            end
        } else {
            end.min(binding.end_frame())
        };
        Some(preview)
    }

    pub(in crate::editor) fn live_midi_recording_preview_for_track(
        &self,
        track: hex_project::TrackId,
    ) -> Option<LiveMidiRecordingPreview<'_>> {
        self.live_midi_recording_preview(|b| b.track() == track)
    }

    pub(in crate::editor) fn live_midi_recording_preview_for_clip(
        &self,
        clip: hex_project::ClipId,
    ) -> Option<LiveMidiRecordingPreview<'_>> {
        self.live_midi_recording_preview(|b| b.clip() == Some(clip))
    }
}
