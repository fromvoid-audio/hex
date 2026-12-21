//! Source-local range duplication. Validate the complete destination, then reuse
//! canonical batch admission/overwrite/ID allocation in one atomic model edit.
//! No playback folding, source-start/loop changes or Arrangement placement edits.
use crate::{
    BeatTime, ClipId, Created, Invalid, MAX_MIDI_EXPRESSION_POINTS, MidiExpressionLane,
    MidiExpressiveNoteInsert, MidiLanePoint, MidiNote, MidiSource, NoteExpressionPoint, Project,
    midi_note_capacity,
};

#[derive(Clone, Copy)]
pub(crate) struct Range {
    start: u64,
    end: u64,
    delta: u64,
    destination_end: u64,
    pub(crate) source_length: BeatTime,
    pub(crate) count: usize,
}
impl Range {
    pub(crate) fn capture(
        source: &MidiSource,
        start: BeatTime,
        end: BeatTime,
    ) -> Result<Self, Invalid> {
        let delta = end
            .raw()
            .checked_sub(start.raw())
            .filter(|n| *n > 0)
            .ok_or(Invalid("midi source range must be positive"))?;
        let destination_end = end
            .raw()
            .checked_add(delta)
            .ok_or(Invalid("midi source range destination overflow"))?;
        if source.notes().len() > midi_note_capacity() {
            return Err(Invalid("midi note limit reached"));
        }
        let mut range = Self {
            start: start.raw(),
            end: end.raw(),
            delta,
            destination_end,
            source_length: BeatTime::from_raw(source.source_length().raw().max(destination_end)),
            count: 0,
        };
        for note in source.notes() {
            if range.clipped_span(note)?.is_some() {
                range.count += 1;
            }
        }
        Ok(range)
    }
    fn clipped_span(self, note: &MidiNote) -> Result<Option<(u64, u64)>, Invalid> {
        let end = note
            .start()
            .raw()
            .checked_add(note.duration().raw())
            .ok_or(Invalid("midi note end overflow"))?
            .min(self.end);
        let start = note.start().raw().max(self.start);
        if start >= end {
            return Ok(None);
        }
        Ok(Some((start, end)))
    }
    fn copy(self, note: &MidiNote) -> Result<Option<MidiExpressiveNoteInsert>, Invalid> {
        let Some((start, end)) = self.clipped_span(note)? else {
            return Ok(None);
        };
        let duration_raw = end - start;
        let lead_trim = start
            .checked_sub(note.start().raw())
            .ok_or(Invalid("midi note clip start underflow"))?;
        let raw_points = note.expression_points();
        let expression_points = if raw_points.is_empty() {
            Vec::new()
        } else {
            let first = raw_points.partition_point(|p| p.offset.raw() < lead_trim);
            let slice = &raw_points[first..];
            let keep = slice.partition_point(|p| p.offset.raw() - lead_trim <= duration_raw);
            let retained = &slice[..keep];
            let mut points = Vec::new();
            points
                .try_reserve_exact(retained.len())
                .map_err(|_| Invalid("could not reserve duplicated note expression"))?;
            for &point in retained {
                points.push(NoteExpressionPoint {
                    offset: BeatTime::from_raw(point.offset.raw() - lead_trim),
                    ..point
                });
            }
            points
        };
        Ok(Some(MidiExpressiveNoteInsert {
            active: note.active(),
            start: BeatTime::from_raw(
                start
                    .checked_add(self.delta)
                    .ok_or(Invalid("midi source range note overflow"))?,
            ),
            duration: BeatTime::from_raw(duration_raw),
            pitch: note.pitch(),
            channel: note.channel(),
            velocity: note.velocity(),
            expression: note.expression(),
            expression_points,
        }))
    }
    fn duplicate_expression_lanes(
        self,
        lanes: &[MidiExpressionLane],
    ) -> Result<Option<Vec<MidiExpressionLane>>, Invalid> {
        if lanes.is_empty() {
            return Ok(None);
        }
        let mut duplicated = Vec::new();
        duplicated
            .try_reserve_exact(lanes.len())
            .map_err(|_| Invalid("could not reserve duplicated expression lanes"))?;
        let mut total_points = 0_usize;
        for lane in lanes {
            let mut points = Vec::new();
            let before_count = lane
                .points
                .iter()
                .filter(|p| p.beat.raw() < self.end)
                .count();
            let copied_count = lane
                .points
                .iter()
                .filter(|p| p.beat.raw() >= self.start && p.beat.raw() < self.end)
                .count();
            let after_count = lane
                .points
                .iter()
                .filter(|p| p.beat.raw() >= self.destination_end)
                .count();
            let lane_len = before_count
                .checked_add(copied_count)
                .and_then(|n| n.checked_add(after_count))
                .ok_or(Invalid("midi expression lane point overflow"))?;
            total_points = total_points
                .checked_add(lane_len)
                .filter(|&n| n <= MAX_MIDI_EXPRESSION_POINTS)
                .ok_or(Invalid("midi expression lane point limit reached"))?;
            points
                .try_reserve_exact(lane_len)
                .map_err(|_| Invalid("could not reserve duplicated expression lane points"))?;
            for &point in &lane.points {
                if point.beat.raw() < self.end {
                    points.push(point);
                }
            }
            for &point in &lane.points {
                let raw = point.beat.raw();
                if raw >= self.start && raw < self.end {
                    points.push(MidiLanePoint {
                        beat: BeatTime::from_raw(
                            raw.checked_add(self.delta)
                                .ok_or(Invalid("midi expression lane beat overflow"))?,
                        ),
                        ..point
                    });
                }
            }
            for &point in &lane.points {
                if point.beat.raw() >= self.destination_end {
                    points.push(point);
                }
            }
            if !points.is_empty() {
                duplicated.push(MidiExpressionLane {
                    kind: lane.kind,
                    points,
                });
            }
        }
        crate::midi::validate_expression_lanes(&duplicated, self.source_length)?;
        Ok(Some(duplicated))
    }
}
pub(crate) fn duplicate(
    project: &mut Project,
    clip: ClipId,
    start: BeatTime,
    end: BeatTime,
) -> Result<Created, Invalid> {
    let source = project
        .midi_source(clip)
        .ok_or(Invalid("midi clip no longer exists"))?;
    let range = Range::capture(source, start, end)?;
    let volume = project
        .midi_clip_volume(clip)
        .ok_or(Invalid("midi clip no longer exists"))?
        .duplicated_range(start, end, range.source_length)?;
    let lanes = range.duplicate_expression_lanes(source.expression_lanes())?;
    let mut insert = Vec::new();
    insert
        .try_reserve_exact(range.count)
        .map_err(|_| Invalid("could not reserve midi range notes"))?;
    for note in source.notes() {
        if let Some(note) = range.copy(note)? {
            insert.push(note);
        }
    }
    let created =
        crate::midi_batch::edit_range_expressive(project, clip, insert, range.source_length)?;
    if let Some(lanes) = lanes {
        project.midi_source_mut(clip)?.expression_lanes = lanes;
    }
    project.replace_midi_clip_volume(clip, volume)?;
    Ok(created)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Command, Editor};

    #[test]
    fn range_capture_validates_bounds_and_counts_contained_notes() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "m".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let Created::Clip(clip) = editor
            .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(4).unwrap(),
            }))
            .unwrap()
        else {
            panic!("clip")
        };
        editor
            .execute(Command::from(crate::MidiCommand::AddMidiNote {
                clip,
                start: BeatTime::ZERO,
                duration: BeatTime::from_quarters(1).unwrap(),
                pitch: 60,
                channel: 0,
                velocity: 100,
            }))
            .unwrap();
        let source = editor.project().midi_source(clip).unwrap();
        assert!(
            Range::capture(
                source,
                BeatTime::from_quarters(2).unwrap(),
                BeatTime::from_quarters(2).unwrap()
            )
            .is_err()
        );
        let captured =
            Range::capture(source, BeatTime::ZERO, BeatTime::from_quarters(2).unwrap()).unwrap();
        assert_eq!(captured.count, 1);
        assert_eq!(captured.source_length, BeatTime::from_quarters(4).unwrap());
    }

    #[test]
    fn duplicate_midi_source_range_preserves_mpe_expression_points_and_expression_lanes() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "mpe".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let Created::Clip(clip) = editor
            .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
                track,
                start: BeatTime::ZERO,
                length: BeatTime::from_quarters(8).unwrap(),
            }))
            .unwrap()
        else {
            panic!("clip")
        };
        let q = |n| BeatTime::from_quarters(n).unwrap();
        let expr = crate::NoteExpression {
            pitch_offset_cents: 125,
            timbre: 80,
            pressure: 64,
        };
        // Note spans [0, 3) with expression points at offsets 0, 1, 2, 3.
        // Duplicating [1, 3) clips it to [1, 3) -> copied to [3, 5) with duration 2
        // and rebased expression offsets 0, 1, 2 (dropping offset 0 before lead_trim=1).
        let note_points = vec![
            NoteExpressionPoint {
                offset: q(0),
                pitch_offset_cents: 10,
                timbre: 20,
                pressure: 30,
            },
            NoteExpressionPoint {
                offset: q(1),
                pitch_offset_cents: 40,
                timbre: 50,
                pressure: 60,
            },
            NoteExpressionPoint {
                offset: q(2),
                pitch_offset_cents: 70,
                timbre: 80,
                pressure: 90,
            },
            NoteExpressionPoint {
                offset: q(3),
                pitch_offset_cents: 100,
                timbre: 110,
                pressure: 120,
            },
        ];
        editor
            .execute(Command::from(
                crate::MidiCommand::AddMidiNotesWithExpression {
                    clip,
                    notes: vec![MidiExpressiveNoteInsert {
                        active: true,
                        start: q(0),
                        duration: q(3),
                        pitch: 60,
                        channel: 2,
                        velocity: 100,
                        expression: expr,
                        expression_points: note_points,
                    }],
                },
            ))
            .unwrap();
        editor
            .execute(Command::from(crate::MidiCommand::SetMidiExpressionLane {
                clip,
                kind: crate::MidiLaneKind::ControlChange(1),
                points: vec![
                    MidiLanePoint {
                        beat: q(0),
                        channel: 0,
                        value: 10,
                    },
                    MidiLanePoint {
                        beat: q(2),
                        channel: 0,
                        value: 99,
                    },
                    MidiLanePoint {
                        beat: q(4),
                        channel: 0,
                        value: 55, // inside destination [3, 5) -> overwritten
                    },
                    MidiLanePoint {
                        beat: q(6),
                        channel: 0,
                        value: 77, // after destination -> preserved
                    },
                ],
            }))
            .unwrap();

        editor
            .execute(Command::from(
                crate::MidiCommand::DuplicateMidiSourceRange {
                    clip,
                    start: q(1),
                    end: q(3),
                },
            ))
            .unwrap();

        let source = editor.project().midi_source(clip).unwrap();
        let duplicated_note = source
            .notes()
            .iter()
            .find(|n| n.start() == q(3))
            .expect("duplicated note at beat 3");
        assert_eq!(duplicated_note.duration(), q(2));
        assert_eq!(duplicated_note.expression(), expr);
        assert_eq!(
            duplicated_note.expression_points(),
            &[
                NoteExpressionPoint {
                    offset: q(0),
                    pitch_offset_cents: 40,
                    timbre: 50,
                    pressure: 60,
                },
                NoteExpressionPoint {
                    offset: q(1),
                    pitch_offset_cents: 70,
                    timbre: 80,
                    pressure: 90,
                },
                NoteExpressionPoint {
                    offset: q(2),
                    pitch_offset_cents: 100,
                    timbre: 110,
                    pressure: 120,
                },
            ]
        );

        let lane = source
            .expression_lane(crate::MidiLaneKind::ControlChange(1))
            .expect("mod wheel lane preserved");
        assert_eq!(
            lane.points,
            vec![
                MidiLanePoint {
                    beat: q(0),
                    channel: 0,
                    value: 10,
                },
                MidiLanePoint {
                    beat: q(2),
                    channel: 0,
                    value: 99,
                },
                MidiLanePoint {
                    beat: q(4),
                    channel: 0,
                    value: 99,
                },
                MidiLanePoint {
                    beat: q(6),
                    channel: 0,
                    value: 77,
                },
            ]
        );
        Project::from_snapshot(editor.project().snapshot())
            .expect("duplicated expressive range must round-trip snapshot");
    }
}
