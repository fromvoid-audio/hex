//! Held Arrangement gate reconciliation and tempo-cut retiming for prepared VST3 generators.
use super::super::SessionPlaybackError;
use super::{FrameContext, INCOMPATIBLE_HANDOFF};
use crate::Track;
use crate::mutable_instrument::{
    MutableOccurrence, MutableOccurrenceKey, MutableOccurrenceSignature,
    authored_gate::MAX_FOREIGN_NOTES,
};
use hex_project::TrackId;

/// Reconcile still-held Arrangement gates against the candidate track at `cut`.
///
/// Exact matches stay untouched; same-occurrence gate-end edits adopt their
/// updated deadline; and vanished, muted, or pitch/channel/velocity-changed
/// held notes cut to `cut.performance` so the first candidate frame emits
/// their exact matching `NoteOff` (`note_id`, pitch, channel) at offset 0.
pub(super) fn reconcile_held_gates(
    track: &Track,
    track_id: TrackId,
    bypassed: bool,
    notes: &mut [MutableOccurrence],
    cut: &FrameContext,
) -> Result<bool, SessionPlaybackError> {
    let mut unmatched = [false; MAX_FOREIGN_NOTES];
    for (flag, note) in unmatched.iter_mut().zip(notes.iter()) {
        *flag = !note.note_off_sent && note.gate_end_frame > cut.performance;
    }
    if !unmatched.contains(&true) {
        return Ok(false);
    }
    let mut changed = false;
    if !bypassed {
        let end = cut
            .arrangement
            .checked_add(1)
            .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
        let mut overflow = false;
        track
            .for_each_mutable_midi_span(cut.arrangement, end, |span| {
                let signature = arrangement_signature(track_id, cut.loop_pass, span);
                let Some(deadline) = span
                    .gate_end
                    .checked_sub(cut.arrangement)
                    .and_then(|remaining| cut.performance.checked_add(remaining))
                else {
                    overflow = true;
                    return;
                };
                let (new_onset, _, new_pitch, new_channel, new_velocity) = signature.details();
                for (flag, note) in unmatched.iter_mut().zip(notes.iter_mut()) {
                    if !*flag {
                        continue;
                    }
                    if note.signature == signature && note.gate_end_frame == deadline {
                        *flag = false;
                        continue;
                    }
                    let (old_onset, _, old_pitch, old_channel, old_velocity) =
                        note.signature.details();
                    if note.signature.key() == signature.key()
                        && (old_onset, old_pitch, old_channel, old_velocity)
                            == (new_onset, new_pitch, new_channel, new_velocity)
                    {
                        note.signature = signature;
                        note.gate_end_frame = deadline;
                        // Foreign authored gates have no engine release tail.
                        note.quiet_deadline_frame = deadline;
                        changed = true;
                        *flag = false;
                    }
                }
            })
            .map_err(|_| SessionPlaybackError::MutableInstrumentEvents)?;
        if overflow {
            return Err(SessionPlaybackError::ArithmeticOverflow);
        }
    }
    for (flag, note) in unmatched.into_iter().zip(notes.iter_mut()) {
        if flag {
            note.gate_end_frame = cut.performance;
            note.quiet_deadline_frame = cut.performance;
            changed = true;
        }
    }
    Ok(changed)
}

fn arrangement_signature(
    track: TrackId,
    loop_pass: u64,
    span: &crate::midi_compile::CompiledNoteSpan,
) -> MutableOccurrenceSignature {
    MutableOccurrenceSignature::from_parts(
        MutableOccurrenceKey::new(track, span.clip, span.note, span.iteration, loop_pass),
        span.onset_beat,
        span.gate_end_beat,
        span.pitch,
        span.channel,
        span.velocity,
    )
}

pub(super) fn retime_held_gates(
    track: &Track,
    track_id: TrackId,
    notes: &mut [MutableOccurrence],
    cut: &FrameContext,
    arrangement: u64,
) -> Result<(), SessionPlaybackError> {
    let mut unmatched = [false; MAX_FOREIGN_NOTES];
    for (flag, note) in unmatched.iter_mut().zip(notes.iter()) {
        *flag = !note.note_off_sent && note.gate_end_frame >= cut.performance;
    }
    if !unmatched.contains(&true) {
        return Ok(());
    }
    let end = arrangement
        .checked_add(1)
        .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
    // Include the preceding frame so a note ending exactly at the new
    // cursor can send its original NoteOff at the first candidate sample.
    track
        .for_each_mutable_midi_span(arrangement.saturating_sub(1), end, |span| {
            let signature = arrangement_signature(track_id, cut.loop_pass, span);
            if let Some(deadline) = span
                .gate_end
                .checked_sub(arrangement)
                .and_then(|remaining| cut.performance.checked_add(remaining))
            {
                for (flag, note) in unmatched.iter_mut().zip(notes.iter_mut()) {
                    if *flag && note.signature == signature {
                        note.gate_end_frame = deadline;
                        // Foreign authored gates have no engine release tail.
                        note.quiet_deadline_frame = deadline;
                        *flag = false;
                    }
                }
            }
        })
        .map_err(|_| SessionPlaybackError::MutableInstrumentEvents)?;
    if unmatched
        .iter()
        .zip(notes)
        .any(|(unmatched, note)| *unmatched && note.gate_end_frame > cut.performance)
    {
        return Err(INCOMPATIBLE_HANDOFF);
    }
    Ok(())
}
