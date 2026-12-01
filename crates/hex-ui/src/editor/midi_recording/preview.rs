//! Live Arrangement MIDI recording preview snapshot for realtime track lane
//! and piano-roll painting.
use super::*;

impl EditorView {
    /// Snapshot of the currently recording (or pending-commit) Arrangement MIDI
    /// take for realtime painting on the track lane and open piano roll.
    pub(in crate::editor) fn live_midi_recording_preview(
        &self,
    ) -> Option<LiveMidiRecordingPreview> {
        if self.midi_editor.recorder.generation != self.project_generation
            || !matches!(
                self.midi_editor.recorder.mode,
                Mode::Capturing | Mode::Finishing | Mode::Ready | Mode::Committing
            )
        {
            return None;
        }
        let binding = self.midi_editor.recorder.binding.as_ref()?;
        if !matches!(
            binding.capture_route(),
            hex_engine::midi_capture::MidiCaptureRoute::Arrangement
        ) {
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
        let mut notes = Vec::new();
        if let Some(finalized) = self.midi_editor.recorder.notes.as_ref() {
            notes.reserve(finalized.len());
            for note in finalized.iter() {
                let end = note.end_frame.max(note.start_frame.saturating_add(1));
                live_end = live_end.max(end);
                notes.push((note.start_frame, end, note.pitch, false));
            }
        } else if let Some(take) = self.midi_editor.recorder.take.as_ref() {
            let completed = take.notes();
            notes.reserve(completed.len().saturating_add(16));
            for note in completed {
                let end = note.end_frame.max(note.start_frame.saturating_add(1));
                live_end = live_end.max(end);
                notes.push((note.start_frame, end, note.pitch, false));
            }
            for held in take.held_notes() {
                let end = live_end.max(held.start_frame.saturating_add(1));
                live_end = live_end.max(end);
                notes.push((held.start_frame, end, held.pitch, true));
            }
        }
        if !binding.is_open_ended() {
            live_end = live_end.min(binding.end_frame());
        }
        Some(LiveMidiRecordingPreview {
            track: binding.track(),
            clip: binding.clip(),
            start_frame,
            end_frame: live_end,
            notes,
        })
    }

    pub(in crate::editor) fn live_midi_recording_preview_for_track(
        &self,
        track: hex_project::TrackId,
    ) -> Option<LiveMidiRecordingPreview> {
        self.live_midi_recording_preview()
            .filter(|preview| preview.track == track)
    }
}
