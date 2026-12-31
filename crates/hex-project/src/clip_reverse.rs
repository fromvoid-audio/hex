//! Atomic Arrangement reflection. Whole clips keep their placement. A time
//! selection mirrors the split pieces and intervening gaps on each selected row.
//! Both operations use finite read windows without rewriting source media or notes.
use crate::{
    AudioClipEdit, AudioContentView, ClipId, ContentWindow, Created, Invalid, MAX_CLIPS, Project,
};
use std::{collections::BTreeSet, sync::Arc};

pub(crate) fn apply_range(
    project: &mut Project,
    range: &crate::TimeRange,
) -> Result<Created, Invalid> {
    let mut candidate = project.clone();
    // Preserve the material outside the selection without introducing fades.
    crate::split_tracks::apply_range(&mut candidate, range, None)?;
    let tempo = project.tempo_map();
    let first = tempo.frame_to_beat(range.start())?.raw();
    let last = tempo.frame_to_beat(range.end())?.raw();
    let mut ids = Vec::new();
    for &track in range.tracks() {
        let row = candidate.track_mut(track)?;
        for clip in &mut row.content.audio_clips {
            let end = clip
                .start
                .checked_add(clip.duration)
                .ok_or(Invalid("audio clip end overflow"))?;
            if clip.start >= range.start() && end <= range.end() {
                let start = range.start() + (range.end() - end);
                let duration = clip.duration;
                if start != clip.start {
                    crate::audio_edit::move_clip(clip, start, tempo)?;
                    if clip.start != start || clip.duration != duration {
                        return Err(Invalid(
                            "tempo changes prevent exact audio reversal in this range",
                        ));
                    }
                }
                ids.push(clip.id);
            }
        }
        // Use the same beat boundaries as the MIDI split so adjacent edges stay joined.
        for clip in &mut row.content.midi_clips {
            let end = clip
                .start
                .raw()
                .checked_add(clip.length.raw())
                .ok_or(Invalid("midi clip end overflow"))?;
            if clip.start.raw() >= first && end <= last {
                clip.start = crate::BeatTime::from_raw(first + (last - end));
                ids.push(clip.id);
            }
        }
    }
    if ids.is_empty() {
        return Err(Invalid("no clips in the selected time range"));
    }
    apply(&mut candidate, ids)?;
    candidate.validate_in_place()?;
    *project = candidate;
    Ok(Created::None)
}

pub(crate) fn apply(project: &mut Project, ids: Vec<ClipId>) -> Result<Created, Invalid> {
    if ids.is_empty() || ids.len() > MAX_CLIPS {
        return Err(Invalid(
            "reverse requires a bounded arrangement clip selection",
        ));
    }
    let selected = ids.iter().copied().collect::<BTreeSet<_>>();
    if selected.len() != ids.len() {
        return Err(Invalid("reverse selection contains duplicate clips"));
    }
    let mut rows = Vec::new();
    let mut found = 0;
    for (index, track) in project.tracks.iter().enumerate() {
        let audio = track
            .clips()
            .iter()
            .filter(|c| selected.contains(&c.id()))
            .count();
        let midi = track
            .midi_clips()
            .iter()
            .filter(|c| selected.contains(&c.id()))
            .count();
        if audio + midi > 0 {
            found += audio + midi;
            rows.push((index, track.clone()));
        }
    }
    if found != ids.len() {
        return Err(Invalid("selected arrangement clip no longer exists"));
    }
    // Stage only selected rows. A later refusal discards the entire edit.
    for (_, track) in &mut rows {
        for clip in &mut track.content.audio_clips {
            if !selected.contains(&clip.id) {
                continue;
            }
            reverse_audio(clip, project.clip_alias(clip.id).is_some())?;
            crate::audio_edit::validate_clip(project, clip)?;
        }
        for clip in &mut track.content.midi_clips {
            if !selected.contains(&clip.id) {
                continue;
            }
            let end = clip
                .playback_offset
                .raw()
                .checked_add(clip.length.raw())
                .ok_or(Invalid("midi reverse window overflow"))?;
            let mut view = clip.content_view.unwrap_or(ContentWindow::new(
                clip.playback_offset.raw(),
                end,
                false,
            )?);
            view.reversed = !view.reversed;
            clip.content_view =
                (!(!view.reversed && view.start == clip.playback_offset.raw() && view.end == end))
                    .then_some(view);
            clip.source_playback()?;
        }
    }
    for (index, row) in rows {
        project.tracks[index] = row;
    }
    Ok(Created::None)
}

pub(crate) fn reverse_audio(clip: &mut crate::Clip, linked: bool) -> Result<(), Invalid> {
    let plain = clip.edit.is_none();
    let mut edit = clip
        .audio_edit()
        .cloned()
        .unwrap_or_else(|| AudioClipEdit::capture(clip));
    if let Some(mut view) = edit.content_view {
        view.window.reversed = !view.window.reversed;
        let identity = !view.window.reversed
            && view.base_start_delta == 0
            && view.window.start == 0
            && view.window.end == view.base_length()?
            && view.base_view_start == edit.view_start
            && view.base_view_end == edit.view_end
            && view.base_placement == edit.placement;
        edit.content_view = (!identity).then_some(view);
        // An alias created after the first reversal now owns this
        // shared domain even when the read window returns to identity.
        if identity && view.restore_plain && !linked && edit == AudioClipEdit::capture(clip) {
            clip.edit = None;
        } else {
            clip.edit = Some(Arc::new(edit));
        }
    } else {
        if edit.repeat_lead_in.is_some() {
            return Err(Invalid(
                "reversing a looped audio clip with a play-start lead-in is not yet supported",
            ));
        }
        let length = edit
            .placement
            .map_or(edit.view_end - edit.view_start, |p| p.outer_length.length());
        edit.content_view = Some(AudioContentView {
            restore_plain: plain,
            base_view_start: edit.view_start,
            base_view_end: edit.view_end,
            base_placement: edit.placement,
            base_start_delta: 0,
            window: ContentWindow::new(0, length, true)?,
            read_resampler: crate::WarpResampler::default(),
        });
        clip.edit = Some(Arc::new(edit));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AudioDomainClock, BeatTime, Command, Editor, WarpResampler};

    #[test]
    fn linking_reversed_audio_keeps_the_shared_root_when_returning_to_forward() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Imported { clip, .. } = editor
            .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
                name: "audio".into(),
                path: "audio.wav".into(),
                sample_rate: 48_000,
                frames: 48_000,
            }))
            .unwrap()
        else {
            panic!("audio")
        };
        editor
            .execute(Command::from(crate::ClipCommand::ReverseClips(vec![clip])))
            .unwrap();
        let Created::Clips { first: copy, .. } = editor
            .execute(Command::from(crate::ClipCommand::DuplicateAliasClips(
                vec![clip],
            )))
            .unwrap()
        else {
            panic!("copy")
        };
        let linked = editor.project().snapshot();
        editor
            .execute(Command::from(crate::ClipCommand::ReverseClips(vec![clip])))
            .unwrap();
        let project = editor.project();
        let forward = project.clip(clip).unwrap().audio_edit().unwrap();
        let reversed = project.clip(copy).unwrap().audio_edit().unwrap();
        assert!(forward.content_view.is_none());
        assert!(reversed.content_view.unwrap().window.reversed);
        assert!(Arc::ptr_eq(
            &forward.domain.content,
            &reversed.domain.content
        ));
        assert_eq!(
            Project::from_snapshot(project.snapshot()).unwrap(),
            *project
        );
        assert!(editor.undo());
        assert_eq!(editor.project().snapshot(), linked);
    }

    #[test]
    fn long_plain_reverse_keeps_source_and_history() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Imported { clip, .. } = editor
            .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
                name: "long".into(),
                path: "long.wav".into(),
                sample_rate: 48_000,
                frames: 20_000_000,
            }))
            .unwrap()
        else {
            panic!("audio fixture")
        };
        editor
            .execute(Command::from(crate::ClipCommand::SetClipFades {
                clip,
                fade_in: 0,
                fade_out: 0,
            }))
            .unwrap();
        let before = editor.project().snapshot();
        editor
            .execute(Command::from(crate::ClipCommand::ReverseClips(vec![clip])))
            .unwrap();
        let reversed = editor.project().snapshot();
        let clip = editor.project().clip(clip).unwrap();
        assert_eq!(
            clip.audio_edit().unwrap().plain_reversed_source(clip),
            Some((0, 20_000_000))
        );
        assert!(editor.undo());
        assert_eq!(editor.project().snapshot(), before);
        assert!(editor.redo());
        assert_eq!(editor.project().snapshot(), reversed);
    }

    #[test]
    fn plain_reversed_source_reports_exact_extent_and_rejects_processing() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Imported { clip, .. } = editor
            .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
                name: "source".into(),
                path: "source.wav".into(),
                sample_rate: 48_000,
                frames: 8_000,
            }))
            .unwrap()
        else {
            panic!("audio fixture")
        };
        editor
            .execute(Command::from(crate::ClipCommand::SetClipFades {
                clip,
                fade_in: 0,
                fade_out: 0,
            }))
            .unwrap();
        editor
            .execute(Command::from(crate::ClipCommand::TrimClipEdge {
                clip,
                edge: crate::TrimEdge::Left,
                frame: 1_000,
            }))
            .unwrap();
        editor
            .execute(Command::from(crate::ClipCommand::ReverseClips(vec![clip])))
            .unwrap();
        let clip = editor.project().clip(clip).unwrap();
        let edit = clip.audio_edit().unwrap();
        assert_eq!(
            edit.plain_reversed_source(clip),
            Some((clip.source_offset(), clip.duration()))
        );

        let mut pitch = edit.clone();
        Arc::make_mut(&mut pitch.domain).pitch_cents = 100;
        assert_eq!(pitch.plain_reversed_source(clip), None);
        let mut looping = edit.clone();
        Arc::make_mut(&mut looping.domain).looping = true;
        assert_eq!(looping.plain_reversed_source(clip), None);
        let mut crop = edit.clone();
        crop.view_start += 1;
        assert_eq!(crop.plain_reversed_source(clip), None);
        let mut forward = edit.clone();
        forward.content_view.as_mut().unwrap().window.reversed = false;
        assert_eq!(forward.plain_reversed_source(clip), None);
    }
    #[test]
    fn musical_unwarped_reverse_projects_the_retained_source_cycle_edges() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Imported { clip, .. } = editor
            .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
                name: "loop".into(),
                path: "loop.wav".into(),
                sample_rate: 48_000,
                frames: 8_000,
            }))
            .unwrap()
        else {
            panic!("fixture")
        };
        for command in [
            Command::from(crate::ClipCommand::SetClipLooping {
                clip,
                looping: true,
            }),
            Command::from(crate::ClipCommand::SetClipSourcePhase { clip, phase: 2_000 }),
            Command::from(crate::ClipCommand::TrimClipEdge {
                clip,
                edge: crate::TrimEdge::Right,
                frame: 18_000,
            }),
            Command::from(crate::ClipCommand::SetAudioClipMusical {
                clip,
                enabled: true,
            }),
            Command::from(crate::ClipCommand::ReverseClips(vec![clip])),
        ] {
            editor.execute(command).unwrap();
        }
        let project = editor.project();
        let clip = project.clip(clip).unwrap();
        assert_eq!((clip.start(), clip.duration()), (0, 18_000));
        let projection = clip.repeat_cycles(project.tempo_map()).unwrap().unwrap();
        let plan = projection.cycles();
        let frame = |elapsed| projection.frame_at_elapsed(elapsed).unwrap();
        let seams = plan.seams().unwrap();
        assert_eq!(plan.count(), 3);
        assert_eq!(frame(i128::from(seams.boundary(0).unwrap())), 4_000);
        assert_eq!(frame(i128::from(seams.boundary(1).unwrap())), 12_000);
        let (first, last) = plan.full_bounds(0).unwrap();
        assert_eq!((frame(first), frame(last)), (-4_000, 4_000));
    }

    #[test]
    fn reverse_twice_preserves_exact_plain_and_edited_audio_snapshots_and_undo() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 32).unwrap();
        let Created::Imported { clip, .. } = editor
            .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
                name: "Original".into(),
                path: "Original.wav".into(),
                sample_rate: 48_000,
                frames: 8_000,
            }))
            .unwrap()
        else {
            panic!("fixture")
        };
        for edited in [false, true] {
            if edited {
                editor
                    .execute(Command::from(crate::ClipCommand::SetAudioClipPitch {
                        clip,
                        cents: 50,
                    }))
                    .unwrap();
            }
            let before = editor.project().snapshot();
            editor
                .execute(Command::from(crate::ClipCommand::ReverseClips(vec![clip])))
                .unwrap();
            let reversed = editor.project().snapshot();
            assert_ne!(before, reversed);
            editor
                .execute(Command::from(crate::ClipCommand::ReverseClips(vec![clip])))
                .unwrap();
            assert_eq!(editor.project().snapshot(), before);
            assert!(editor.undo());
            assert_eq!(editor.project().snapshot(), reversed);
            assert!(editor.redo());
            assert_eq!(editor.project().snapshot(), before);
        }
        let before = editor.project().snapshot();
        assert!(
            editor
                .execute(Command::from(crate::ClipCommand::ReverseClips(vec![
                    clip, clip
                ])))
                .is_err()
        );
        assert_eq!(editor.project().snapshot(), before);
    }
    #[test]
    fn new_views_read_with_v2_and_edits_keep_a_migrated_v1_law() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 32).unwrap();
        let Created::Imported { clip, .. } = editor
            .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
                name: "musical".into(),
                path: "musical.wav".into(),
                sample_rate: 48_000,
                frames: 48_000,
            }))
            .unwrap()
        else {
            panic!("fixture")
        };
        editor
            .execute(Command::from(crate::ClipCommand::SetAudioClipMusical {
                clip,
                enabled: true,
            }))
            .unwrap();
        editor
            .execute(Command::from(crate::ClipCommand::ReverseClips(vec![clip])))
            .unwrap();
        let edit = editor.project().clip(clip).unwrap().audio_edit().unwrap();
        let view = edit.content_view.unwrap();
        assert!(matches!(edit.domain.clock, AudioDomainClock::Beats(_)));
        assert_eq!(view.read_resampler, WarpResampler::V2);
        assert!(view.has_explicit_read_resampler(edit.domain.clock));
        assert!(!view.has_explicit_read_resampler(AudioDomainClock::Frames(1)));
        // A saved musical view migrates to v1; later direction and trim edits
        // keep that law rather than silently changing its rendered PCM.
        let mut snapshot = editor.project().snapshot();
        let crate::TrackContentSnapshot::Hybrid { audio_clips, .. } =
            &mut snapshot.tracks[0].content
        else {
            panic!("hybrid track")
        };
        let migrated = audio_clips[0].edit.as_mut().unwrap();
        let clock = migrated.domain.clock;
        let view = migrated.content_view.as_mut().unwrap();
        view.read_resampler = AudioContentView::implied_read_resampler(clock);
        view.window = ContentWindow::new(view.window.start, view.window.end, false).unwrap();
        let mut editor = Editor::new(Project::from_snapshot(snapshot).unwrap(), 8).unwrap();
        editor
            .execute(Command::from(crate::ClipCommand::ReverseClips(vec![clip])))
            .unwrap();
        let start = editor.project().clip(clip).unwrap().start();
        editor
            .execute(Command::from(crate::ClipCommand::TrimClipEdge {
                clip,
                edge: crate::TrimEdge::Right,
                frame: start + 12_000,
            }))
            .unwrap();
        let view = editor
            .project()
            .clip(clip)
            .unwrap()
            .audio_edit()
            .unwrap()
            .content_view
            .unwrap();
        assert!(view.window.reversed);
        assert_eq!(view.read_resampler, WarpResampler::V1);
    }
    #[test]
    fn reverse_midi_trim_split_and_console_transfer_preserve_editable_source() {
        let b = |n| BeatTime::from_quarters(n).unwrap();
        let mut e = Editor::new(Project::new(48_000).unwrap(), 32).unwrap();
        let Created::Track(track) = e
            .execute(Command::from(crate::MidiCommand::AddMidiTrack {
                name: "midi".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let Created::Clip(clip) = e
            .execute(Command::from(crate::MidiCommand::PlaceMidiClip {
                track,
                start: b(0),
                length: b(2),
            }))
            .unwrap()
        else {
            panic!("clip")
        };
        e.execute(Command::from(crate::MidiCommand::SetMidiClipSource {
            clip,
            source_length: b(8),
            source_start: b(2),
            loop_start: b(0),
            loop_end: b(8),
            looping: false,
            length: b(2),
        }))
        .unwrap();
        e.execute(Command::from(crate::MidiCommand::AddMidiNote {
            clip,
            start: b(1),
            duration: b(3),
            pitch: 60,
            channel: 2,
            velocity: 99,
        }))
        .unwrap();
        let Created::Track(other) = e
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "untouched".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let untouched = e.project().track(other).unwrap().clone();
        let original = e.project().snapshot();
        e.execute(Command::from(crate::ClipCommand::ReverseClips(vec![clip])))
            .unwrap();
        assert!(untouched.ptr_eq(e.project().track(other).unwrap()));
        assert_eq!(
            Project::from_snapshot(e.project().snapshot()).unwrap(),
            *e.project()
        );
        let source = e.project().midi_clip(clip).unwrap().source_identity();
        e.execute(Command::from(crate::MidiCommand::TrimMidiClipEdge {
            clip,
            edge: crate::TrimEdge::Right,
            beat: b(3),
        }))
        .unwrap();
        let c = e.project().midi_clip(clip).unwrap();
        assert_eq!(c.notes()[0].start(), b(1));
        assert_eq!(c.source_start(), b(1));
        let tuples = |c: &crate::MidiClip| {
            c.source_playback()
                .unwrap()
                .note_occurrences(c.notes()[0].start(), c.notes()[0].duration())
                .unwrap()
                .iter()
                .map(|o| (o.timeline_start(), o.gate_duration()))
                .collect::<Vec<_>>()
        };
        assert_eq!(tuples(c), vec![(b(0), b(3))]);
        assert_ne!(
            c.source_identity(),
            source,
            "explicit source-start rewind uses copy-on-write source metadata"
        );
        let Created::Scene(scene) = e
            .execute(Command::from(crate::ClipCommand::AddScene {
                name: "scene".into(),
            }))
            .unwrap()
        else {
            panic!("scene")
        };
        let before = e.project().snapshot();
        let c = e.project().midi_clip(clip).unwrap();
        for target in [
            Some(crate::SessionSceneTarget::Existing(scene)),
            Some(crate::SessionSceneTarget::Insert { before: None }),
            None,
        ] {
            let mut copy = Editor::new(e.project().clone(), 8).unwrap();
            let command = match target {
                Some(scene) => crate::ClipCommand::CopyArrangementMidiToNewSessionTrack {
                    initial_gain: None,
                    source: clip,
                    before_track: None,
                    scene,
                },
                None => crate::ClipCommand::CopyArrangementMidiToSession {
                    source: clip,
                    scene,
                },
            };
            copy.execute(command.into())
                .expect("copy the directed window");
            let restored = Project::from_snapshot(copy.project().snapshot()).unwrap();
            let cell = &restored.session_cells()[0];
            let crate::SessionCellContent::Midi(midi) = cell.content() else {
                panic!("midi")
            };
            let preview = restored
                .preview_console_clip_in_arrangement(
                    cell.track(),
                    cell.scene(),
                    midi.id(),
                    track,
                    b(8),
                )
                .unwrap();
            let crate::ClipGroupContent::Midi(returned) = preview.content else {
                panic!("clip")
            };
            assert_eq!(returned.content_view(), c.content_view());
            assert_eq!(
                returned.source_playback().unwrap(),
                c.source_playback().unwrap()
            );
            assert_eq!(returned.notes()[0].start(), b(1));
            assert_ne!(returned.notes()[0].id(), c.notes()[0].id());
            let occupied = copy.project().snapshot();
            assert!(
                copy.execute(
                    crate::ClipCommand::CopyArrangementClipToConsoleCell {
                        clip,
                        track: cell.track(),
                        scene: cell.scene()
                    }
                    .into()
                )
                .is_err()
            );
            assert_eq!(copy.project().snapshot(), occupied);
            assert!(copy.undo());
            assert_eq!(copy.project().snapshot().session, before.session);
            assert_eq!(copy.project().tracks(), e.project().tracks());
        }
        let mut exhausted = e.project().clone();
        exhausted.next_id = u64::MAX - 1;
        let before = exhausted.snapshot();
        assert!(
            exhausted
                .apply(Command::from(crate::MidiCommand::SplitMidiClip {
                    clip,
                    beat: b(1)
                }))
                .is_err()
        );
        assert_eq!(exhausted.snapshot(), before);
        e.execute(Command::from(crate::MidiCommand::SplitMidiClip {
            clip,
            beat: b(1),
        }))
        .unwrap();
        let clips = e.project().track(track).unwrap().midi_clips();
        assert_eq!(clips.len(), 2);
        assert_eq!(tuples(&clips[0]), vec![(b(0), b(1))]);
        assert_eq!(tuples(&clips[1]), vec![(b(0), b(2))]);
        assert_eq!(clips[0].source_start(), b(1));
        assert_eq!(clips[1].source_start(), b(1));
        assert_eq!(original.tracks[0].id, track.value());
    }
}
