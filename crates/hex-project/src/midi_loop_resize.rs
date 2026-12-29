//! Metadata-only Arrangement loop edits. The existing source playback law owns
//! phase, note gates and elapsed windows; the occupancy planner owns replacement.
//! A preview never clones notes or becomes a caller-submitted replacement.
use crate::{
    BeatTime, Created, Invalid, MidiClip, MidiOneShotBoundary, MidiSourcePlayback, Project,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MidiViewResizeOperation {
    /// Enable Repeat and move the left edge, retaining the ending beat.
    RepeatOuterStart { beat: BeatTime },
    /// Explicit corner gesture: capture the visible one-shot range, or retain
    /// an authored loop, then enable Repeat and change only outer duration.
    RepeatOuterEnd { beat: BeatTime },
    /// Move the first visible repeat boundary, retaining outer occupancy and
    /// current source phase. In a directed view this authors the forward base
    /// boundary, then reapplies direction; it is not an inverse reflected-seam
    /// gesture. Notes/hidden source content are never rewritten.
    CycleEnd { beat: BeatTime },
    /// Move a forward clip's playback start marker without moving the clip on
    /// the Arrangement timeline.
    /// - When unlooped: keeps Arrangement `start`, `clip_end`, and retained
    ///   loop markers fixed, slipping playback start inside `[0, clip_end)` and
    ///   updating Arrangement `length` to `clip_end - source_start`.
    /// - When looped: keeps Arrangement `start`, `length`, and loop markers
    ///   fixed, allowing `source_start` anywhere in `[0, loop_end)` (including
    ///   a lead-in before `loop_start`).
    PlayStart { source_start: BeatTime },
    /// Advance the source in raw beat ticks without moving either outer edge.
    Slide { ticks: i64 },
    /// Move an unlooped forward clip's end marker without moving Arrangement
    /// `start`, `source_start`, or retained loop markers. Updates Arrangement
    /// `length` to `end - play_start`.
    ClipEnd { end: BeatTime },
    /// Set the clip editor's loop brace (`[loop_start, loop_end)`) and looping
    /// flag. Arrangement `start` and `length` always stay fixed, and
    /// `source_start` is never moved by loop-start edits (supporting lead-in
    /// before `loop_start`; only clamped if enabling looping with
    /// `source_start >= end`).
    ScopeRange {
        start: BeatTime,
        end: BeatTime,
        looping: bool,
    },
    /// Activate a forward scope and pin the first read to its beginning.
    /// This also resets any offset left by an earlier outer-edge resize.
    FollowScope { start: BeatTime, end: BeatTime },
}

/// Opaque Copy geometry for a loop gesture. The command recomputes against the
/// current canonical clip; this value grants no mutation or validation authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MidiClipLoopResize {
    pub(crate) content_view: Option<crate::ContentWindow>,
    start: BeatTime,
    length: BeatTime,
    source_length: BeatTime,
    source_start: BeatTime,
    loop_start: BeatTime,
    loop_end: BeatTime,
    playback_offset: BeatTime,
}
impl MidiClipLoopResize {
    pub fn start(self) -> BeatTime {
        self.start
    }
    pub fn length(self) -> BeatTime {
        self.length
    }
    pub fn source_length(self) -> BeatTime {
        self.source_length
    }
    pub fn source_start(self) -> BeatTime {
        self.source_start
    }
    pub fn loop_start(self) -> BeatTime {
        self.loop_start
    }
    pub fn loop_end(self) -> BeatTime {
        self.loop_end
    }
    pub fn playback_offset(self) -> BeatTime {
        self.playback_offset
    }
    // The part before loop_start plays only once. Wrap backwards
    // within the repeating part without bringing back a hidden intro.
    fn offset_for_left_edge(self, old_start: BeatTime) -> Result<BeatTime, Invalid> {
        let intro = self
            .loop_start
            .raw()
            .saturating_sub(self.source_start.raw());
        let offset = self.playback_offset.raw();
        let shifted =
            i128::from(offset) + i128::from(self.start.raw()) - i128::from(old_start.raw());
        let elapsed = if offset >= intro && shifted < i128::from(intro) {
            let period = self
                .loop_end
                .raw()
                .checked_sub(self.loop_start.raw())
                .filter(|length| *length > 0)
                .ok_or(Invalid("midi loop is empty"))?;
            i128::from(intro) + (shifted - i128::from(intro)).rem_euclid(i128::from(period))
        } else {
            shifted
        };
        u64::try_from(elapsed)
            .map(BeatTime::from_raw)
            .map_err(|_| Invalid("midi repeat exceeds its source window"))
    }

    pub fn source_playback(self) -> Result<MidiSourcePlayback, Invalid> {
        let playback = MidiSourcePlayback::new(
            self.source_length,
            self.source_start,
            Some((self.loop_start, self.loop_end)),
            self.length,
        )?
        .with_playback_offset(self.playback_offset)?;
        self.content_view
            .map_or(Ok(playback), |view| playback.with_content_window(view))
    }
    /// Logical first boundary after this elapsed window's start. Consumers
    /// must range-check against outer occupancy before painting a handle.
    pub fn first_repeat_boundary(self) -> Option<BeatTime> {
        first_boundary(self.start, self.source_playback().ok()?)
    }
}

fn first_boundary(start: BeatTime, playback: MidiSourcePlayback) -> Option<BeatTime> {
    start
        .raw()
        .checked_add(playback.first_repeat_boundary()?.raw())
        .map(BeatTime::from_raw)
}

impl MidiSourcePlayback {
    /// Elapsed beats until the first repeat boundary after this window's start.
    /// This is not an absolute Arrangement beat. One-shots have no repeat marker.
    pub fn first_repeat_boundary(self) -> Option<BeatTime> {
        if self.unreversed().is_some() {
            return self
                .repeat_boundaries()
                .ok()?
                .and_then(|plan| plan.boundary(0))
                .map(BeatTime::from_raw);
        }
        let (_, end) = self.loop_range()?;
        let phase = self.source_phase_at_elapsed(BeatTime::ZERO)?;
        end.raw()
            .checked_sub(phase.raw())
            .filter(|n| *n > 0)
            .map(BeatTime::from_raw)
    }
}

impl MidiClip {
    /// Keep a finite gate even beyond either end of a one-shot. Negative
    /// source time uses the same blank prefix as a left edge extension.
    pub fn with_content_slide(&self, ticks: i64) -> Result<Self, Invalid> {
        if self.content_view.is_some() {
            return Err(Invalid("cannot slide reversed midi clips"));
        }
        let cursor = i128::from(self.source_start().raw())
            + i128::from(self.playback_offset.raw())
            + i128::from(ticks);
        if self.looping() {
            let start = i128::from(self.loop_start().raw());
            let period = i128::from(self.loop_end().raw()) - start;
            if period <= 0 {
                return Err(Invalid("invalid midi loop length"));
            }
            return self.with_play_start(BeatTime::from_raw(
                (start + (cursor - start).rem_euclid(period)) as u64,
            ));
        }
        let mut next = self.clone();
        let source = std::sync::Arc::make_mut(&mut next.source);
        if cursor < 0 {
            let prefix = BeatTime::from_raw((-cursor) as u64);
            source.prepend(prefix)?;
            next.volume = self.volume.shifted(prefix, source.source_length())?;
        }
        let position =
            u64::try_from(cursor.max(0)).map_err(|_| Invalid("midi slide exceeds beat range"))?;
        let start = position.min(source.effective_end().raw().saturating_sub(1));
        source.source_start = BeatTime::from_raw(start);
        next.playback_offset = BeatTime::from_raw(position - start);
        next.source_playback()?;
        Ok(next)
    }

    /// Clip-local loop brace bounds `[loop_start, loop_end)` in source beats,
    /// retained even while looping is off.
    pub fn scope_range(&self) -> Option<(BeatTime, BeatTime)> {
        Some((self.loop_start(), self.loop_end()))
    }

    /// Playable one-shot `[play_start, clip_end)` span in source beats for an
    /// unlooped clip, anchored at its first read position and Arrangement
    /// length.
    pub fn one_shot_range(&self) -> Option<(BeatTime, BeatTime)> {
        let offset = self
            .content_view
            .map_or(self.playback_offset().raw(), |view| view.start);
        let start = self.source_start().raw().checked_add(offset)?;
        let end = start.checked_add(self.length().raw())?;
        Some((BeatTime::from_raw(start), BeatTime::from_raw(end)))
    }

    /// Clip-editor end marker in source beats. Unlooped clips end at
    /// `play_start + length`; looped clips display a single cycle aligned with
    /// `loop_end`.
    pub fn clip_end(&self) -> Option<BeatTime> {
        if self.looping() {
            Some(self.loop_end())
        } else {
            self.one_shot_range().map(|(_, end)| end)
        }
    }

    /// Preview or materialize a loop-brace edit without cloning note data
    /// unless `source_length` must grow. Arrangement `start` and `length` stay
    /// fixed, and `source_start` stays fixed (including lead-ins before
    /// `loop_start`, clamped only if `looping` is enabled with
    /// `source_start >= end`).
    pub fn with_scope_range(
        &self,
        start: BeatTime,
        end: BeatTime,
        looping: bool,
    ) -> Result<MidiClip, Invalid> {
        self.clone().into_scope_range(start, end, looping)
    }

    /// Preview a single active scope edit with Play Start pinned to its beginning.
    pub fn with_followed_scope(&self, start: BeatTime, end: BeatTime) -> Result<MidiClip, Invalid> {
        if self.content_view.is_some() {
            return Err(Invalid("follow scope requires a forward midi clip"));
        }
        let mut next = self.clone();
        next.playback_offset = BeatTime::ZERO;
        std::sync::Arc::make_mut(&mut next.source).source_start = start;
        next.into_scope_range(start, end, true)
    }

    fn into_scope_range(
        mut self,
        start: BeatTime,
        end: BeatTime,
        looping: bool,
    ) -> Result<Self, Invalid> {
        if start >= end {
            return Err(Invalid("midi scope must be a positive interval"));
        }
        let source = std::sync::Arc::make_mut(&mut self.source);
        if source.source_length < end {
            source.source_length = end;
        }
        if looping && source.source_start >= end {
            source.source_start = start;
        }
        source.loop_start = start;
        source.loop_end = end;
        source.looping = looping;
        crate::midi::validate_clip(self.start, self.length)?;
        self.volume.validate_source_length(self.source_length())?;
        crate::midi::validate_source_boundary(
            self.source_length(),
            self.source_start(),
            self.loop_start(),
            self.loop_end(),
            self.looping(),
            self.one_shot_boundary(),
        )?;
        self.source_playback()?;
        Ok(self)
    }

    /// Slip playback start without moving the clip on the Arrangement timeline
    /// or altering retained loop markers.
    /// - Unlooped: keeps `start` and `clip_end` fixed and updates `length` to
    ///   `clip_end - source_start`.
    /// - Looped: keeps `start` and `length` fixed, allowing lead-in before
    ///   `loop_start` as long as `source_start < loop_end`.
    pub fn with_play_start(&self, source_start: BeatTime) -> Result<MidiClip, Invalid> {
        if self.content_view.is_some() {
            return Err(Invalid(
                "reversed midi clips keep their start in the source controls",
            ));
        }
        let mut next = self.clone();
        if self.looping() {
            if source_start >= self.loop_end() {
                return Err(Invalid("midi play start must precede its loop end"));
            }
            next.playback_offset = BeatTime::ZERO;
            if next.source_start() != source_start {
                std::sync::Arc::make_mut(&mut next.source).source_start = source_start;
            }
        } else {
            let (_, clip_end) = self
                .one_shot_range()
                .ok_or(Invalid("midi clip end exceeds beat range"))?;
            let length = clip_end
                .raw()
                .checked_sub(source_start.raw())
                .filter(|length| *length > 0)
                .ok_or(Invalid("midi play start must precede the clip end"))?;
            next.length = BeatTime::from_raw(length);
            next.playback_offset = BeatTime::ZERO;
            let source = std::sync::Arc::make_mut(&mut next.source);
            if source.source_length < clip_end {
                source.source_length = clip_end;
            }
            source.source_start = source_start;
            source.one_shot_boundary = MidiOneShotBoundary::SourceEnd;
        }
        crate::midi::validate_clip(next.start, next.length)?;
        next.volume.validate_source_length(next.source_length())?;
        crate::midi::validate_source_boundary(
            next.source_length(),
            next.source_start(),
            next.loop_start(),
            next.loop_end(),
            next.looping(),
            next.one_shot_boundary(),
        )?;
        next.source_playback()?;
        Ok(next)
    }

    /// Move an unlooped forward clip's end marker without moving Arrangement
    /// `start`, `source_start`, or retained loop markers.
    pub fn with_clip_end(&self, end: BeatTime) -> Result<MidiClip, Invalid> {
        if self.looping() || self.content_view.is_some() {
            return Err(Invalid(
                "clip end is only editable on forward unlooped midi clips",
            ));
        }
        let (play_start, _) = self
            .one_shot_range()
            .ok_or(Invalid("midi play start exceeds beat range"))?;
        let length = end
            .raw()
            .checked_sub(play_start.raw())
            .filter(|length| *length > 0)
            .ok_or(Invalid("midi clip end must follow play start"))?;
        let mut next = self.clone();
        next.length = BeatTime::from_raw(length);
        let source = std::sync::Arc::make_mut(&mut next.source);
        if source.source_length < end {
            source.source_length = end;
        }
        source.one_shot_boundary = MidiOneShotBoundary::SourceEnd;
        crate::midi::validate_clip(next.start, next.length)?;
        next.volume.validate_source_length(next.source_length())?;
        crate::midi::validate_source_boundary(
            next.source_length(),
            next.source_start(),
            next.loop_start(),
            next.loop_end(),
            false,
            next.one_shot_boundary(),
        )?;
        next.source_playback()?;
        Ok(next)
    }

    /// Read-only counterpart of AudioViewProjection::logical_first_boundary.
    /// A one-shot has no repeat marker, even when it retains authored loop bounds.
    pub fn first_repeat_boundary(&self) -> Option<BeatTime> {
        self.looping().then_some(())?;
        first_boundary(self.start(), self.source_playback().ok()?)
    }

    /// Plan in constant metadata work, without enumerating notes/occurrences.
    /// Ordinary one-shots capture their current finite window, including a
    /// silent tail; previously captured Once sources retain their authored cycle.
    /// Repeats keep the canonical note-on law (no new chase at loop boundaries).
    pub fn preview_loop_resize(
        &self,
        operation: MidiViewResizeOperation,
    ) -> Result<MidiClipLoopResize, Invalid> {
        // An explicit loop gesture authors a forward cycle, then reapplies
        // the finite direction, matching audio's rebase_content contract.
        let directed = self.source_playback()?;
        let playback = directed.unreversed().unwrap_or(directed);
        let offset = playback.playback_offset();
        let beat = match operation {
            MidiViewResizeOperation::RepeatOuterStart { beat }
            | MidiViewResizeOperation::RepeatOuterEnd { beat }
            | MidiViewResizeOperation::CycleEnd { beat } => beat,
            MidiViewResizeOperation::Slide { .. }
            | MidiViewResizeOperation::PlayStart { .. }
            | MidiViewResizeOperation::ClipEnd { .. }
            | MidiViewResizeOperation::ScopeRange { .. }
            | MidiViewResizeOperation::FollowScope { .. } => {
                return Err(Invalid(
                    "midi play start, clip end, or scope is not a loop resize",
                ));
            }
        };
        let from_left = matches!(operation, MidiViewResizeOperation::RepeatOuterStart { .. });
        let delta = if from_left {
            self.start()
                .raw()
                .checked_add(self.length().raw())
                .and_then(|end| end.checked_sub(beat.raw()))
                .filter(|n| *n > 0)
                .ok_or(Invalid("loop outer start must precede clip end"))?
        } else {
            beat.raw()
                .checked_sub(self.start().raw())
                .filter(|n| *n > 0)
                .ok_or(Invalid("loop boundary must follow clip start"))?
        };
        let mut next = MidiClipLoopResize {
            content_view: self.content_view,
            start: self.start(),
            length: self.length(),
            source_length: self.source_length(),
            source_start: self.source_start(),
            loop_start: self.loop_start(),
            loop_end: self.loop_end(),
            playback_offset: offset,
        };
        match operation {
            MidiViewResizeOperation::RepeatOuterStart { .. }
            | MidiViewResizeOperation::RepeatOuterEnd { .. } => {
                if !self.looping() && self.one_shot_boundary() == MidiOneShotBoundary::SourceEnd {
                    let start = self
                        .source_start()
                        .raw()
                        .checked_add(offset.raw())
                        .ok_or(Invalid("loop source window start overflow"))?;
                    let end = start
                        .checked_add(self.length().raw())
                        .ok_or(Invalid("loop source window end overflow"))?;
                    next.loop_start = BeatTime::from_raw(start);
                    next.loop_end = BeatTime::from_raw(end);
                    next.source_length = next.source_length.max(next.loop_end);
                }
                next.length = BeatTime::from_raw(delta);
                if from_left {
                    next.start = beat;
                    if directed.unreversed().is_none() {
                        next.playback_offset = next.offset_for_left_edge(self.start())?;
                    }
                }
            }
            MidiViewResizeOperation::Slide { .. }
            | MidiViewResizeOperation::PlayStart { .. }
            | MidiViewResizeOperation::ClipEnd { .. }
            | MidiViewResizeOperation::ScopeRange { .. }
            | MidiViewResizeOperation::FollowScope { .. } => {
                return Err(Invalid(
                    "midi play start, clip end, or scope is not a loop resize",
                ));
            }
            MidiViewResizeOperation::CycleEnd { .. } => {
                if !self.looping() {
                    return Err(Invalid("first repeat boundary requires an existing loop"));
                }
                let phase = playback
                    .source_phase_at_elapsed(BeatTime::ZERO)
                    .ok_or(Invalid("midi loop phase is unavailable"))?;
                next.loop_end = BeatTime::from_raw(
                    phase
                        .raw()
                        .checked_add(delta)
                        .ok_or(Invalid("midi loop end overflow"))?,
                );
                next.source_length = next.source_length.max(next.loop_end);
                // A retained window can start after many repetitions. Changing
                // the cycle must retain its source phase and iteration, rather
                // than reinterpret the old elapsed number under a new period.
                let old_first = self
                    .loop_end()
                    .raw()
                    .checked_sub(self.source_start().raw())
                    .filter(|n| *n > 0)
                    .ok_or(Invalid("midi first pass is empty"))?;
                if offset.raw() >= old_first {
                    let old_cycle = self
                        .loop_end()
                        .raw()
                        .checked_sub(self.loop_start().raw())
                        .filter(|n| *n > 0)
                        .ok_or(Invalid("midi loop is empty"))?;
                    let ordinal = (offset.raw() - old_first) / old_cycle;
                    let new_first = next
                        .loop_end
                        .raw()
                        .checked_sub(next.source_start.raw())
                        .filter(|n| *n > 0)
                        .ok_or(Invalid("midi loop end must follow source start"))?;
                    let new_cycle = next
                        .loop_end
                        .raw()
                        .checked_sub(next.loop_start.raw())
                        .filter(|n| *n > 0)
                        .ok_or(Invalid("midi loop end must follow loop start"))?;
                    let phase_offset = phase
                        .raw()
                        .checked_sub(next.loop_start.raw())
                        .ok_or(Invalid("midi loop phase precedes its loop"))?;
                    next.playback_offset = BeatTime::from_raw(
                        ordinal
                            .checked_mul(new_cycle)
                            .and_then(|n| n.checked_add(new_first))
                            .and_then(|n| n.checked_add(phase_offset))
                            .ok_or(Invalid("midi resized playback window overflow"))?,
                    );
                }
            }
        }
        if let Some(view) = next.content_view {
            next.content_view = Some(crate::ContentWindow::new(
                next.playback_offset.raw(),
                next.playback_offset
                    .raw()
                    .checked_add(next.length.raw())
                    .ok_or(Invalid("midi loop read window overflow"))?,
                view.reversed,
            )?);
        }
        crate::midi::validate_clip(next.start, next.length)?;
        crate::midi::validate_source_boundary(
            next.source_length,
            next.source_start,
            next.loop_start,
            next.loop_end,
            true,
            MidiOneShotBoundary::LoopEnd,
        )?;
        // Extent only grows. Existing note/volume bounds remain valid without
        // scanning either authored collection during a pointer preview.
        next.source_playback()?;
        Ok(next)
    }
}

pub(crate) fn apply(
    project: &mut Project,
    clip: crate::ClipId,
    operation: MidiViewResizeOperation,
) -> Result<Created, Invalid> {
    let original = project
        .midi_clip(clip)
        .ok_or(Invalid("midi clip no longer exists"))?;
    if let MidiViewResizeOperation::Slide { ticks } = operation {
        return crate::clip_group::replace_midi(project, original.with_content_slide(ticks)?);
    }
    if let MidiViewResizeOperation::PlayStart { source_start } = operation {
        let candidate = original.with_play_start(source_start)?;
        if candidate == *original {
            return Ok(Created::None);
        }
        return crate::clip_group::replace_midi(project, candidate);
    }
    if let MidiViewResizeOperation::ClipEnd { end } = operation {
        let candidate = original.with_clip_end(end)?;
        if candidate == *original {
            return Ok(Created::None);
        }
        return crate::clip_group::replace_midi(project, candidate);
    }
    let scope = match operation {
        MidiViewResizeOperation::ScopeRange {
            start,
            end,
            looping,
        } => Some(original.with_scope_range(start, end, looping)?),
        MidiViewResizeOperation::FollowScope { start, end } => {
            Some(original.with_followed_scope(start, end)?)
        }
        _ => None,
    };
    if let Some(candidate) = scope {
        if candidate == *original {
            return Ok(Created::None);
        }
        return crate::clip_group::replace_midi(project, candidate);
    }
    let next = original.preview_loop_resize(operation)?;
    crate::clip_group::replace_midi(project, materialize(original, next))
}

pub(crate) fn materialize(original: &MidiClip, next: MidiClipLoopResize) -> MidiClip {
    let mut candidate = original.clone();
    candidate.start = next.start;
    candidate.content_view = next.content_view;
    candidate.length = next.length;
    candidate.playback_offset = next.playback_offset;
    let source = std::sync::Arc::make_mut(&mut candidate.source);
    if source.source_length != next.source_length {
        source.source_length = next.source_length;
    }
    source.source_start = next.source_start;
    source.loop_start = next.loop_start;
    source.loop_end = next.loop_end;
    source.looping = true;
    source.one_shot_boundary = MidiOneShotBoundary::LoopEnd;
    candidate
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Command, Editor};

    #[test]
    fn preview_loop_resize_enables_repeat_and_rejects_zero_end() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "m".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let Created::Clip(clip_id) = editor
            .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(4).unwrap(),
            }))
            .unwrap()
        else {
            panic!("clip")
        };
        let clip = editor.project().midi_clip(clip_id).unwrap();
        assert!(
            clip.preview_loop_resize(MidiViewResizeOperation::RepeatOuterEnd {
                beat: BeatTime::ZERO,
            })
            .is_err()
        );
        let resized = clip
            .preview_loop_resize(MidiViewResizeOperation::RepeatOuterEnd {
                beat: BeatTime::from_quarters(8).unwrap(),
            })
            .unwrap();
        assert_eq!(resized.length(), BeatTime::from_quarters(8).unwrap());
        assert_eq!(
            resized.first_repeat_boundary(),
            Some(BeatTime::from_quarters(4).unwrap())
        );
    }

    fn slide_fixture() -> (Editor, crate::ClipId) {
        let b = |quarters: u64| BeatTime::from_quarters(quarters).unwrap();
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "m".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let Created::Clip(clip_id) = editor
            .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
                track,
                start: b(4),
                length: b(4),
            }))
            .unwrap()
        else {
            panic!("clip")
        };
        editor
            .execute(Command::from(crate::MidiCommand::AddMidiNote {
                clip: clip_id,
                start: BeatTime::from_ratio(1, 4).unwrap(),
                duration: BeatTime::from_ratio(1, 4).unwrap(),
                pitch: 60,
                channel: 0,
                velocity: 100,
            }))
            .unwrap();

        (editor, clip_id)
    }

    #[test]
    fn left_repeat_keeps_the_original_note_phase_across_successive_resizes() {
        let (mut editor, id) = slide_fixture();
        let beat = |n| BeatTime::from_quarters(n).unwrap();
        for (start, phase) in [(2, 2), (0, 0), (5, 1)] {
            let operation = MidiViewResizeOperation::RepeatOuterStart { beat: beat(start) };
            editor
                .execute(Command::from(crate::MidiCommand::ResizeMidiClipView {
                    clip: id,
                    operation,
                }))
                .unwrap();
            let clip = editor.project().midi_clip(id).unwrap();
            assert_eq!(clip.start(), beat(start));
            assert_eq!(clip.length(), beat(8 - start));
            assert_eq!(
                clip.source_playback()
                    .unwrap()
                    .source_phase_at_elapsed(BeatTime::ZERO),
                Some(beat(phase))
            );
        }
        let clip = editor.project().midi_clip(id).unwrap();
        assert!(
            clip.preview_loop_resize(MidiViewResizeOperation::RepeatOuterStart { beat: beat(8) })
                .is_err()
        );
    }

    #[test]
    fn content_slide_preserves_hidden_notes_and_wraps_only_loops() {
        let (editor, id) = slide_fixture();
        let original = editor.project().midi_clip(id).unwrap();
        let b = |n| BeatTime::from_quarters(n).unwrap();
        let ticks = b(5).raw() as i64;
        let right = original.with_content_slide(-ticks).unwrap();
        assert_eq!(
            right.notes()[0].start().raw(),
            original.notes()[0].start().raw() + b(5).raw()
        );
        let left = right.with_content_slide(2 * ticks).unwrap();
        assert_eq!(left.one_shot_range().unwrap().0, b(10));
        assert_eq!(left.length(), b(4));
        let looped = original
            .with_scope_range(b(1), b(3), true)
            .unwrap()
            .with_play_start(b(1))
            .unwrap();
        for delta in [-ticks, ticks] {
            let moved = looped.with_content_slide(delta).unwrap();
            assert_eq!(moved.source_start(), b(2));
            assert_eq!(moved.length(), b(4));
        }
    }

    #[test]
    fn follow_scope_pins_first_read_and_history_to_the_scope_beginning() {
        let b = |quarters| BeatTime::from_quarters(quarters).unwrap();
        for setup in [
            MidiViewResizeOperation::PlayStart { source_start: b(2) },
            MidiViewResizeOperation::RepeatOuterStart { beat: b(2) },
        ] {
            let (mut editor, clip) = slide_fixture();
            let resize = |operation| {
                Command::from(crate::MidiCommand::ResizeMidiClipView { clip, operation })
            };
            editor.execute(resize(setup)).unwrap();
            let before = editor.project().snapshot();
            let old = editor.project().midi_clip(clip).unwrap();
            let (start, end) = (b(1), b(4));
            assert!(old.with_followed_scope(start, start).is_err());
            let preview = old.with_followed_scope(start, end).unwrap();
            assert_eq!(
                (preview.start(), preview.length()),
                (old.start(), old.length())
            );
            assert_eq!(preview.scope_range(), Some((start, end)));
            assert_eq!(
                preview
                    .source_playback()
                    .unwrap()
                    .source_phase_at_elapsed(BeatTime::ZERO),
                Some(start)
            );
            assert_eq!(preview.source_start(), start);
            assert_eq!(preview.notes(), old.notes());
            editor
                .execute(resize(MidiViewResizeOperation::FollowScope { start, end }))
                .unwrap();
            assert_eq!(editor.project().midi_clip(clip), Some(&preview));
            let after = editor.project().snapshot();
            assert!(editor.undo());
            assert_eq!(editor.project().snapshot(), before);
            assert!(editor.redo());
            assert_eq!(editor.project().snapshot(), after);
        }
    }

    #[test]
    fn scope_range_is_independent_loop_brace_and_play_start_and_clip_end_slip_cleanly() {
        let b = |quarters: u64| BeatTime::from_quarters(quarters).unwrap();
        let (mut editor, clip_id) = slide_fixture();
        // Editing the unlooped loop brace updates only loop_start/loop_end, never
        // moving Arrangement bounds or play_start.
        let before_scope = editor.project().snapshot();
        editor
            .execute(Command::from(crate::MidiCommand::ResizeMidiClipView {
                clip: clip_id,
                operation: MidiViewResizeOperation::ScopeRange {
                    start: b(1),
                    end: b(3),
                    looping: false,
                },
            }))
            .unwrap();
        let scoped = editor.project().midi_clip(clip_id).unwrap();
        assert!(!scoped.looping());
        assert_eq!((scoped.start(), scoped.length()), (b(4), b(4)));
        assert_eq!(scoped.source_start(), b(0));
        assert_eq!(scoped.scope_range(), Some((b(1), b(3))));
        assert_eq!(scoped.clip_end(), Some(b(4)));
        assert!(editor.undo());
        assert_eq!(editor.project().snapshot(), before_scope);
        assert!(editor.redo());

        // Moving PlayStart on an unlooped clip slips without moving Arrangement start,
        // keeps clip_end and loop_range fixed, and sets length = clip_end - source_start.
        editor
            .execute(Command::from(crate::MidiCommand::ResizeMidiClipView {
                clip: clip_id,
                operation: MidiViewResizeOperation::PlayStart { source_start: b(1) },
            }))
            .unwrap();
        let slipped = editor.project().midi_clip(clip_id).unwrap();
        assert_eq!((slipped.start(), slipped.length()), (b(4), b(3)));
        assert_eq!(slipped.source_start(), b(1));
        assert_eq!(slipped.clip_end(), Some(b(4)));
        assert_eq!(slipped.scope_range(), Some((b(1), b(3))));

        // Moving ClipEnd on an unlooped clip updates Arrangement length only, leaving
        // start, source_start, and retained loop markers untouched.
        editor
            .execute(Command::from(crate::MidiCommand::ResizeMidiClipView {
                clip: clip_id,
                operation: MidiViewResizeOperation::ClipEnd { end: b(6) },
            }))
            .unwrap();
        let extended = editor.project().midi_clip(clip_id).unwrap();
        assert_eq!((extended.start(), extended.length()), (b(4), b(5)));
        assert_eq!(extended.source_start(), b(1));
        assert_eq!(extended.clip_end(), Some(b(6)));
        assert_eq!(extended.source_length(), b(6));
        assert_eq!(extended.scope_range(), Some((b(1), b(3))));

        // Enabling looping keeps Arrangement bounds and play_start fixed; clip_end
        // displays the single cycle aligned with loop_end.
        editor
            .execute(Command::from(crate::MidiCommand::ResizeMidiClipView {
                clip: clip_id,
                operation: MidiViewResizeOperation::ScopeRange {
                    start: b(2),
                    end: b(4),
                    looping: true,
                },
            }))
            .unwrap();
        let looped = editor.project().midi_clip(clip_id).unwrap();
        assert!(looped.looping());
        assert_eq!((looped.start(), looped.length()), (b(4), b(5)));
        assert_eq!(looped.source_start(), b(1));
        assert_eq!(looped.scope_range(), Some((b(2), b(4))));
        assert_eq!(looped.clip_end(), Some(b(4)));

        // Looped PlayStart can move before loop_start (lead-in) or inside loop without
        // moving Arrangement start or length.
        editor
            .execute(Command::from(crate::MidiCommand::ResizeMidiClipView {
                clip: clip_id,
                operation: MidiViewResizeOperation::PlayStart { source_start: b(0) },
            }))
            .unwrap();
        let lead_in = editor.project().midi_clip(clip_id).unwrap();
        assert_eq!((lead_in.start(), lead_in.length()), (b(4), b(5)));
        assert_eq!(lead_in.source_start(), b(0));
        assert_eq!(lead_in.scope_range(), Some((b(2), b(4))));
        assert!(lead_in.with_clip_end(b(5)).is_err());
        assert!(lead_in.with_play_start(b(4)).is_err());
        assert!(lead_in.with_scope_range(b(2), b(2), true).is_err());
        assert_eq!(
            Project::from_snapshot(editor.project().snapshot()).unwrap(),
            *editor.project()
        );
    }

    #[test]
    fn enabling_loop_on_shorter_scope_keeps_midi_arrangement_bounds() {
        let b = |quarters: u64| BeatTime::from_quarters(quarters).unwrap();
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "m".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let Created::Clip(clip_id) = editor
            .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
                track,
                start: b(2),
                length: b(4),
            }))
            .unwrap()
        else {
            panic!("clip")
        };
        let before = editor.project().snapshot();
        editor
            .execute(Command::from(crate::MidiCommand::ResizeMidiClipView {
                clip: clip_id,
                operation: MidiViewResizeOperation::ScopeRange {
                    start: b(1),
                    end: b(3),
                    looping: true,
                },
            }))
            .unwrap();
        let looped = editor.project().midi_clip(clip_id).unwrap();
        assert!(looped.looping());
        assert_eq!((looped.start(), looped.length()), (b(2), b(4)));
        assert_eq!(looped.scope_range(), Some((b(1), b(3))));
        let after = editor.project().snapshot();
        assert_eq!(
            Project::from_snapshot(after.clone()).unwrap().snapshot(),
            after
        );
        assert!(editor.undo());
        assert_eq!(editor.project().snapshot(), before);
        assert!(editor.redo());
        assert_eq!(editor.project().snapshot(), after);
    }
}
