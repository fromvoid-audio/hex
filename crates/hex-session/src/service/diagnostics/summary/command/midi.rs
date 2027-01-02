//! Exhaustive privacy-safe projection of `hex_project::MidiCommand`.

use super::Description;
use hex_project::MidiCommand;

pub(super) fn midi_command(value: &MidiCommand) -> Description {
    match value {
        MidiCommand::AddMidiTrack { name } => {
            describe!("add_midi_track"; ["name_redacted_bytes" => name.len()]; omitted="")
        }
        MidiCommand::PlaceMidiClip {
            track,
            start,
            length,
        } => {
            describe!("place_midi_clip"; ["track" => track.value(), "start_beats_q32" => start.raw(), "length_beats_q32" => length.raw()]; omitted="")
        }
        MidiCommand::PlaceMidiClipWithOverwrite {
            track,
            start,
            length,
        } => {
            describe!("place_midi_clip_with_overwrite"; ["track" => track.value(), "start_beats_q32" => start.raw(), "length_beats_q32" => length.raw()]; omitted="")
        }
        MidiCommand::PlaceMidiClipWithNotes {
            track,
            start,
            length,
            notes,
        } => {
            describe!("place_midi_clip_with_notes"; ["track" => track.value(), "start_beats_q32" => start.raw(), "length_beats_q32" => length.raw(), "notes_count" => notes.len()]; omitted="")
        }
        MidiCommand::PlaceMidiClipWithExpressiveNotes {
            track,
            start,
            length,
            notes,
        } => {
            describe!("place_midi_clip_with_expressive_notes"; ["track" => track.value(), "start_beats_q32" => start.raw(), "length_beats_q32" => length.raw(), "notes_count" => notes.len()]; omitted="")
        }
        MidiCommand::PlaceMidiClipWithSourceWindow {
            track,
            start,
            length,
            source_length,
            source_start,
            notes,
        } => {
            let count = match notes {
                hex_project::CapturedNoteBatch::Plain(v) => v.len(),
                hex_project::CapturedNoteBatch::Expressive(v) => v.len(),
            };
            describe!("place_midi_clip_with_source_window"; ["track" => track.value(), "start_beats_q32" => start.raw(), "length_beats_q32" => length.raw(), "source_length_beats_q32" => source_length.raw(), "source_start_beats_q32" => source_start.raw(), "notes_count" => count]; omitted="")
        }
        MidiCommand::ExtendMidiClipWithNotes {
            clip,
            length,
            notes,
        } => {
            describe!("extend_midi_clip_with_notes"; ["clip" => clip.value(), "length_beats_q32" => length.raw(), "notes_count" => notes.len()]; omitted="")
        }
        MidiCommand::ExtendMidiClipWithExpressiveNotes {
            clip,
            length,
            notes,
        } => {
            describe!("extend_midi_clip_with_expressive_notes"; ["clip" => clip.value(), "length_beats_q32" => length.raw(), "notes_count" => notes.len()]; omitted="")
        }
        MidiCommand::TrimMidiClipEdge { clip, beat, .. } => {
            describe!("trim_midi_clip_edge"; ["clip" => clip.value(), "beat_beats_q32" => beat.raw()]; omitted="edge")
        }
        MidiCommand::StretchMidiClipEdge { clip, beat, .. } => {
            describe!("stretch_midi_clip_edge"; ["clip" => clip.value(), "beat_beats_q32" => beat.raw()]; omitted="edge")
        }
        MidiCommand::SplitMidiClip { clip, beat } => {
            describe!("split_midi_clip"; ["clip" => clip.value(), "beat_beats_q32" => beat.raw()]; omitted="")
        }
        MidiCommand::SetMidiClipSource {
            clip,
            source_length,
            source_start,
            loop_start,
            loop_end,
            looping,
            length,
        } => {
            describe!("set_midi_clip_source"; ["clip" => clip.value(), "source_length_beats_q32" => source_length.raw(), "source_start_beats_q32" => source_start.raw(), "loop_start_beats_q32" => loop_start.raw(), "loop_end_beats_q32" => loop_end.raw(), "looping" => looping, "length_beats_q32" => length.raw()]; omitted="")
        }
        MidiCommand::ResizeMidiClipView { clip, .. } => {
            describe!("resize_midi_clip_view"; ["clip" => clip.value()]; omitted="operation")
        }
        MidiCommand::ReplaceMidiClipVolume { clip, .. } => {
            describe!("replace_midi_clip_volume"; ["clip" => clip.value()]; omitted="volume")
        }
        MidiCommand::SetMidiClipGain { clip, gain } => {
            describe!("set_midi_clip_gain"; ["clip" => clip.value(), "millidb" => gain.millidb()]; omitted="")
        }
        MidiCommand::AddMidiNote {
            clip,
            start,
            duration,
            pitch,
            channel,
            velocity,
        } => {
            describe!("add_midi_note"; ["clip" => clip.value(), "start_beats_q32" => start.raw(), "duration_beats_q32" => duration.raw(), "pitch" => pitch, "channel" => channel, "velocity" => velocity]; omitted="")
        }
        MidiCommand::AddMidiNotes { clip, notes } => {
            describe!("add_midi_notes"; ["clip" => clip.value(), "notes_count" => notes.len()]; omitted="")
        }
        MidiCommand::AddMidiNotesWithExpression { clip, notes } => {
            describe!("add_midi_notes_with_expression"; ["clip" => clip.value(), "notes_count" => notes.len()]; omitted="")
        }
        MidiCommand::SetMidiGenerator { clip, generator } => {
            describe!("set_midi_generator"; ["clip" => clip.value(), "enabled" => generator.is_some()]; omitted="")
        }
        MidiCommand::BakeMidiGenerator { clip } => {
            describe!("bake_midi_generator"; ["clip" => clip.value()]; omitted="")
        }
        MidiCommand::SetMidiPatternMode { clip, enabled } => {
            describe!("set_midi_pattern_mode"; ["clip" => clip.value(), "enabled" => enabled]; omitted="")
        }
        MidiCommand::SetMidiPatternLength {
            clip, pitch, trigs, ..
        } => {
            describe!("set_midi_pattern_length"; ["clip" => clip.value(), "pitch" => pitch, "trigs" => trigs]; omitted="")
        }
        MidiCommand::EditMidiNotes {
            clip,
            remove,
            insert,
        } => {
            describe!("edit_midi_notes"; ["clip" => clip.value(), "remove_count" => remove.len(), "insert_count" => insert.len()]; omitted="")
        }
        MidiCommand::EditMidiNotesWithExpression {
            clip,
            remove,
            insert,
        } => {
            describe!("edit_midi_notes_with_expression"; ["clip" => clip.value(), "remove_count" => remove.len(), "insert_count" => insert.len()]; omitted="")
        }
        MidiCommand::EditMidiNotesWithSourceExtent {
            clip,
            remove,
            insert,
        } => {
            describe!("edit_midi_notes_with_source_extent"; ["clip" => clip.value(), "remove_count" => remove.len(), "insert_count" => insert.len()]; omitted="")
        }
        MidiCommand::EditMidiNotesWithSourcePrefix {
            clip,
            prefix,
            remove,
            insert,
        } => {
            describe!("edit_midi_notes_with_source_prefix"; ["clip" => clip.value(), "prefix_beats_q32" => prefix.raw(), "remove_count" => remove.len(), "insert_count" => insert.len()]; omitted="")
        }
        MidiCommand::DuplicateMidiSourceRange { clip, start, end } => {
            describe!("duplicate_midi_source_range"; ["clip" => clip.value(), "start_beats_q32" => start.raw(), "end_beats_q32" => end.raw()]; omitted="")
        }
        MidiCommand::UpdateMidiNote {
            note,
            start,
            duration,
            pitch,
            channel,
            velocity,
        } => {
            describe!("update_midi_note"; ["note" => note.value(), "start_beats_q32" => start.raw(), "duration_beats_q32" => duration.raw(), "pitch" => pitch, "channel" => channel, "velocity" => velocity]; omitted="")
        }
        MidiCommand::UpdateMidiNotesWithSourcePrefix {
            clip,
            prefix,
            notes,
        } => {
            describe!("update_midi_notes_with_source_prefix"; ["clip" => clip.value(),"prefix_beats_q32" => prefix.raw(),"notes_count" => notes.len()]; omitted="note_data")
        }
        MidiCommand::UpdateMidiNotesWithSourceExtent { clip, notes } => {
            describe!("update_midi_notes_with_source_extent"; ["clip" => clip.value(), "notes_count" => notes.len()]; omitted="")
        }
        MidiCommand::UpdateMidiNotes { clip, notes } => {
            describe!("update_midi_notes"; ["clip" => clip.value(), "notes_count" => notes.len()]; omitted="")
        }
        MidiCommand::SetMidiNotesActive {
            clip,
            notes,
            active,
        } => {
            describe!("set_midi_notes_active"; ["clip" => clip.value(), "notes_count" => notes.len(), "active" => active]; omitted="")
        }
        MidiCommand::SetMidiExpressionLane { clip, kind, points } => {
            describe!("set_midi_expression_lane"; ["clip" => clip.value(), "kind" => format!("{kind:?}"), "points_count" => points.len()]; omitted="point_data")
        }
        MidiCommand::SetMidiNoteExpression {
            clip,
            note,
            expression,
            points,
        } => {
            describe!("set_midi_note_expression"; ["clip" => clip.value(), "note" => note.value(), "pitch_cents" => expression.pitch_offset_cents, "timbre" => expression.timbre, "pressure" => expression.pressure, "points_count" => points.len()]; omitted="point_data")
        }
        MidiCommand::RemoveMidiNote(value0) => {
            describe!("remove_midi_note"; ["value0" => value0.value()]; omitted="")
        }
        MidiCommand::RemoveMidiNotes { clip, notes } => {
            describe!("remove_midi_notes"; ["clip" => clip.value(), "notes_count" => notes.len()]; omitted="")
        }
        MidiCommand::MoveMidiClip { clip, track, start } => {
            describe!("move_midi_clip"; ["clip" => clip.value(), "track" => track.value(), "start_beats_q32" => start.raw()]; omitted="")
        }
        MidiCommand::MoveMidiClipWithOverwrite { clip, track, start } => {
            describe!("move_midi_clip_with_overwrite"; ["clip" => clip.value(), "track" => track.value(), "start_beats_q32" => start.raw()]; omitted="")
        }
        MidiCommand::MoveMidiClipToNewTrack {
            clip,
            name,
            before_track,
            start,
            initial_gain,
        } => {
            describe!("move_midi_clip_to_new_track"; ["clip" => clip.value(), "name_redacted_bytes" => name.len(), "before_track" => before_track.map(|id| id.value()), "start_beats_q32" => start.raw(), "initial_gain" => initial_gain]; omitted="")
        }
        MidiCommand::CopyMidiClipTo { clip, track, start } => {
            describe!("copy_midi_clip_to"; ["clip" => clip.value(), "track" => track.value(), "start_beats_q32" => start.raw()]; omitted="")
        }
        MidiCommand::CopyMidiClipToNewTrack {
            clip,
            name,
            before_track,
            start,
            initial_gain,
        } => {
            describe!("copy_midi_clip_to_new_track"; ["clip" => clip.value(), "name_redacted_bytes" => name.len(), "before_track" => before_track.map(|id| id.value()), "start_beats_q32" => start.raw(), "initial_gain" => initial_gain]; omitted="")
        }
        MidiCommand::RemoveMidiClip(value0) => {
            describe!("remove_midi_clip"; ["value0" => value0.value()]; omitted="")
        }
        MidiCommand::DuplicateMidiClip(value0) => {
            describe!("duplicate_midi_clip"; ["value0" => value0.value()]; omitted="")
        }
    }
}
