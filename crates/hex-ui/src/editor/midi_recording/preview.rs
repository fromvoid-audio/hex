//! Live Arrangement MIDI recording preview snapshot for realtime track lane
//! and piano-roll painting.
use super::*;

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

    /// (start, end, pitch, held) in Arrangement frames. Keep the held
    /// cursor independent of completed notes from earlier loop passes.
    pub(in crate::editor) fn notes(&self) -> impl Iterator<Item = (u64, u64, u8, bool)> + '_ {
        self.completed
            .iter()
            .map(|note| {
                let end = note.end_frame.max(note.start_frame.saturating_add(1));
                (note.start_frame, end, note.pitch, false)
            })
            .chain(
                self.take
                    .into_iter()
                    .flat_map(|take| take.held_notes_at(self.cursor, self.performance))
                    .map(|held| (held.start_frame, held.end_frame, held.pitch, true)),
            )
    }
}

impl EditorView {
    /// Snapshot of the currently recording (or pending-commit) Arrangement MIDI
    /// take for realtime painting on the track lane and open piano roll.
    pub(super) fn live_midi_recording_preview(
        &self,
        matches: impl FnOnce(&MidiTakeBinding) -> bool,
    ) -> Option<LiveMidiRecordingPreview<'_>> {
        if self.midi_editor.recorder.generation != self.project_generation
            || !matches!(
                self.midi_editor.recorder.mode,
                Mode::Capturing | Mode::Finishing | Mode::Ready | Mode::Committing
            )
        {
            return None;
        }
        let binding = self.midi_editor.recorder.binding.as_ref()?;
        if !matches(binding)
            || !matches!(
                binding.capture_route(),
                hex_engine::midi_capture::MidiCaptureRoute::Arrangement
            )
        {
            return None;
        }
        let start_frame = self
            .midi_editor
            .recorder
            .take
            .as_ref()
            .map_or_else(|| binding.first_frame(), MidiTake::first_frame);
        let mut live_end = if let Some(stop) = self.midi_editor.recorder.stop_frame {
            stop.max(start_frame)
        } else {
            self.audio_status()
                .map_or(start_frame, |status| status.position.load(Acquire))
                .max(start_frame)
        };
        if !binding.is_open_ended() {
            live_end = live_end.min(binding.end_frame());
        }
        let recorder = &self.midi_editor.recorder;
        let (completed, take) = if let Some(notes) = recorder.notes.as_deref() {
            (notes, None)
        } else if let Some(take) = recorder.take.as_ref() {
            (take.notes(), Some(take))
        } else {
            (&[][..], None)
        };
        let mut preview = LiveMidiRecordingPreview {
            clip: binding.clip(),
            start_frame,
            end_frame: live_end,
            completed,
            take,
            cursor: live_end,
            performance: self
                .audio_status()
                .map(|status| status.performance_frame.load(Acquire)),
        };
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
