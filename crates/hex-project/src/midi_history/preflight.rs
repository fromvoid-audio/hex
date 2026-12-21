//! Borrowed command routing and no-op preflight before the native fence.
use super::*;

impl Command {
    /// Closed native sampler composition family. This is only routing; actual
    /// command provenance and adjacent snapshots are checked by Editor.
    pub fn supports_sampler_midi_edit(&self) -> bool {
        match self {
            Self::Clip(cmd) => matches!(
                cmd.as_ref(),
                ClipCommand::AddScene { .. }
                    | ClipCommand::CreateSessionMidiClip { .. }
                    | ClipCommand::CopyArrangementMidiToSession { .. }
                    | ClipCommand::ClearSessionCell { .. }
                    | ClipCommand::SetSessionMidiClipSource { .. }
            ),
            Self::Midi(cmd) => matches!(
                cmd.as_ref(),
                MidiCommand::PlaceMidiClip { .. }
                    | MidiCommand::PlaceMidiClipWithOverwrite { .. }
                    | MidiCommand::DuplicateMidiClip(_)
                    | MidiCommand::RemoveMidiClip(_)
                    | MidiCommand::AddMidiNote { .. }
                    | MidiCommand::AddMidiNotes { .. }
                    | MidiCommand::EditMidiNotes { .. }
                    | MidiCommand::DuplicateMidiSourceRange { .. }
                    | MidiCommand::UpdateMidiNote { .. }
                    | MidiCommand::UpdateMidiNotes { .. }
                    | MidiCommand::UpdateMidiNotesWithSourceExtent { .. }
                    | MidiCommand::SetMidiNotesActive { .. }
                    | MidiCommand::RemoveMidiNote(_)
                    | MidiCommand::RemoveMidiNotes { .. }
                    | MidiCommand::ReplaceMidiClipVolume { .. }
                    | MidiCommand::SetMidiClipGain { .. }
                    | MidiCommand::SetMidiClipSource { .. }
            ),
            _ => false,
        }
    }
    /// Borrowed preflight without a project clone. Normalize owned batch updates
    /// in place so no-op detection is bounded and does not allocate before admission.
    pub fn prepare_sampler_midi_edit(&mut self, project: &Project) -> Result<bool, Invalid> {
        const MISSING: Invalid = Invalid("midi edit target is unavailable");
        let grow_source = matches!(
            self.as_midi(),
            Some(MidiCommand::UpdateMidiNotesWithSourceExtent { .. })
        );
        match self {
            Self::Midi(cmd) => match cmd.as_mut() {
                MidiCommand::SetMidiNotesActive {
                    clip,
                    notes,
                    active,
                } => {
                    if notes.is_empty() || notes.len() > crate::midi_note_capacity() {
                        return Err(Invalid("invalid midi activation batch size"));
                    }
                    notes.sort_unstable();
                    if notes.windows(2).any(|pair| pair[0] == pair[1]) {
                        return Err(Invalid("duplicate midi activation note"));
                    }
                    let source = project.midi_source(*clip).ok_or(MISSING)?;
                    let mut matched = 0usize;
                    let mut changed = false;
                    for note in &source.notes {
                        if notes.binary_search(&note.id).is_ok() {
                            matched += 1;
                            changed |= note.active != *active;
                        }
                    }
                    if matched != notes.len() {
                        return Err(MISSING);
                    }
                    return Ok(changed);
                }
                MidiCommand::ReplaceMidiClipVolume { clip, volume } => {
                    let source = project.midi_source(*clip).ok_or(MISSING)?;
                    volume.validate_source_length(source.source_length())?;
                    let original = project.midi_clip_volume(*clip).ok_or(MISSING)?;
                    return Ok(original != &volume.clone().with_clip_gain(original.clip_gain()));
                }
                MidiCommand::SetMidiClipGain { clip, gain } => {
                    return Ok(project.midi_clip_volume(*clip).ok_or(MISSING)?.clip_gain() != *gain);
                }
                MidiCommand::DuplicateMidiSourceRange { clip, start, end } => {
                    let source = project.midi_source(*clip).ok_or(MISSING)?;
                    let range = crate::midi_source_range::Range::capture(source, *start, *end)?;
                    let volume = project.midi_clip_volume(*clip).ok_or(MISSING)?;
                    let copied = volume.duplicated_range(*start, *end, range.source_length)?;
                    return Ok(range.count > 0
                        || range.source_length != source.source_length()
                        || &copied != volume);
                }
                MidiCommand::UpdateMidiNote {
                    note,
                    start,
                    duration,
                    pitch,
                    channel,
                    velocity,
                } => {
                    let (clip, length) =
                        crate::midi::find_note_source(project, *note).ok_or(MISSING)?;
                    crate::midi::validate_note(
                        *start, *duration, length, *pitch, *channel, *velocity,
                    )?;
                    let old = project
                        .midi_source(clip)
                        .and_then(|s| s.notes.iter().find(|n| n.id == *note))
                        .ok_or(MISSING)?;
                    return Ok((
                        old.start,
                        old.duration,
                        old.pitch,
                        old.channel,
                        old.velocity,
                    ) != (*start, *duration, *pitch, *channel, *velocity));
                }
                MidiCommand::UpdateMidiNotes { clip, notes }
                | MidiCommand::UpdateMidiNotesWithSourceExtent { clip, notes } => {
                    if notes.is_empty() || notes.len() > crate::midi_note_capacity() {
                        return Err(Invalid("invalid midi update batch size"));
                    }
                    notes.sort_unstable_by_key(|n| n.note);
                    if notes.windows(2).any(|n| n[0].note == n[1].note) {
                        return Err(Invalid("duplicate midi note update"));
                    }
                    let source = project.midi_source(*clip).ok_or(MISSING)?;
                    let length = if grow_source {
                        crate::midi::extended_update_source_length(source.source_length(), notes)?
                    } else {
                        source.source_length()
                    };
                    for n in notes.iter() {
                        crate::midi::validate_note(
                            n.start, n.duration, length, n.pitch, n.channel, n.velocity,
                        )?;
                    }
                    let mut matched = 0;
                    let mut changed = false;
                    for old in &source.notes {
                        if let Ok(index) = notes.binary_search_by_key(&old.id, |n| n.note) {
                            let n = &notes[index];
                            matched += 1;
                            changed |= (
                                old.start,
                                old.duration,
                                old.pitch,
                                old.channel,
                                old.velocity,
                            ) != (n.start, n.duration, n.pitch, n.channel, n.velocity);
                        }
                    }
                    if matched != notes.len() {
                        return Err(MISSING);
                    }
                    return Ok(changed);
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
                    let old = project.midi_clip(*clip).ok_or(MISSING)?;
                    crate::midi::validate_clip(old.start, *length)?;
                    validate_source_edit(
                        &old.source,
                        *source_length,
                        *source_start,
                        *loop_start,
                        *loop_end,
                        *looping,
                    )?;
                    return Ok(old.length != *length
                        || source_values(&old.source)
                            != (
                                *source_length,
                                *source_start,
                                *loop_start,
                                *loop_end,
                                *looping,
                            ));
                }
                _ => {}
            },
            Self::Clip(cmd) => match cmd.as_mut() {
                ClipCommand::ClearSessionCell { track, scene }
                    if project.session_cell(*track, *scene).is_none() =>
                {
                    if project.track(*track).is_none()
                        || !project.session.scenes.iter().any(|s| s.id == *scene)
                    {
                        return Err(MISSING);
                    }
                    return Ok(false);
                }
                ClipCommand::SetSessionMidiClipSource {
                    clip,
                    source_length,
                    source_start,
                    loop_start,
                    loop_end,
                    looping,
                } => {
                    let old = project.session_midi_clip(*clip).ok_or(MISSING)?;
                    validate_source_edit(
                        &old.source,
                        *source_length,
                        *source_start,
                        *loop_start,
                        *loop_end,
                        *looping,
                    )?;
                    return Ok(source_values(&old.source)
                        != (
                            *source_length,
                            *source_start,
                            *loop_start,
                            *loop_end,
                            *looping,
                        ));
                }
                _ => {}
            },
            _ => {}
        }
        Plan::capture(self, project)?.ok_or(Invalid("unsupported midi edit command"))?;
        Ok(true)
    }
}
fn source_values(s: &MidiSource) -> (BeatTime, BeatTime, BeatTime, BeatTime, bool) {
    (
        s.source_length,
        s.source_start,
        s.loop_start,
        s.loop_end,
        s.looping,
    )
}
fn validate_source_edit(
    s: &MidiSource,
    length: BeatTime,
    start: BeatTime,
    loop_start: BeatTime,
    loop_end: BeatTime,
    looping: bool,
) -> Result<(), Invalid> {
    crate::midi::validate_source_boundary(
        length,
        start,
        loop_start,
        loop_end,
        looping,
        s.one_shot_boundary(),
    )?;
    for n in &s.notes {
        crate::midi::validate_note(n.start, n.duration, length, n.pitch, n.channel, n.velocity)?;
    }
    Ok(())
}
