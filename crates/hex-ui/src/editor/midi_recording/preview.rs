//! Live Arrangement MIDI recording preview snapshot for realtime track lane
//! and piano-roll painting.
use super::*;

impl LiveMidiRecordingPreview<'_> {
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
                    .flat_map(MidiTake::held_notes)
                    .map(|held| {
                        let end = self.cursor.max(held.start_frame.saturating_add(1));
                        (held.start_frame, end, held.pitch, true)
                    }),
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
