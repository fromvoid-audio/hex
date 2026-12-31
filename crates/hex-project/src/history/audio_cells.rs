use super::*;
use crate::{BeatTime, ClipCommand, SceneId, SessionAudioRepeat, SessionCellContent};

/// A finished interval before the final cell in a continuous recording.
/// The endpoint is exclusive and relative to the first recorded sample.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CapturedAudioCell {
    pub track: crate::TrackId,
    pub scene: SceneId,
    pub end_frame: u64,
    pub period: Option<BeatTime>,
}

impl Editor {
    /// Import one file and publish only the final project. The import identifies
    /// the last destination and its repeat mode. Each earlier interval adds
    /// one Undo step, but only the first clip owns the asset creation step.
    /// Preparation sees the same final cell result as a single file import.
    pub fn execute_audio_cells_prepared<T, E: From<Invalid>>(
        &mut self,
        mut import: Command,
        earlier: &[CapturedAudioCell],
        prepare: impl FnOnce(&Project, &[Created]) -> Result<T, E>,
    ) -> Result<(Created, T), E> {
        let Some(ClipCommand::ImportPreparedSessionAudioClip {
            track,
            scene,
            name,
            source_sample_rate,
            source_frames,
            playback_frames,
            source_start,
            source_end,
            repeat,
            ..
        }) = import.as_clip_mut()
        else {
            return Err(Invalid("expected a prepared console recording").into());
        };
        if earlier.len() >= crate::MAX_SCENES
            || *source_start != 0
            || *source_end != *playback_frames
            || *source_frames != *playback_frames
            || *source_sample_rate != self.project.sample_rate()
            || matches!(repeat, SessionAudioRepeat::Once)
        {
            return Err(Invalid("invalid console recording or cell count").into());
        }
        let name = name.clone();
        let final_cell = CapturedAudioCell {
            track: *track,
            scene: *scene,
            end_frame: *source_end,
            period: match *repeat {
                SessionAudioRepeat::Musical(period) => Some(period),
                _ => None,
            },
        };
        for cell in earlier.iter().chain([&final_cell]) {
            if self
                .project
                .track(cell.track)
                .is_none_or(|t| t.is_group() || t.instrument().is_some())
            {
                return Err(Invalid("recording needs an audio track").into());
            }
        }
        let mut staged = Self::with_shared_project(self.project_arc(), self.capacity);
        let first = earlier.first().copied().unwrap_or(final_cell);
        *track = first.track;
        *scene = first.scene;
        *source_end = first.end_frame;
        *repeat = first.repeat();
        if first.end_frame > final_cell.end_frame
            || staged
                .project
                .session_cell(first.track, first.scene)
                .is_some()
        {
            return Err(Invalid("invalid or occupied console recording destination").into());
        }
        let mut last = staged.execute(import)?;
        let Some(SessionCellContent::Audio(audio)) =
            staged.project.session_cell(first.track, first.scene)
        else {
            return Err(Invalid("recording did not create an audio clip").into());
        };
        let asset = audio.asset();
        for (prior, next) in earlier
            .iter()
            .zip(earlier.iter().skip(1).chain([&final_cell]))
        {
            if next.end_frame > final_cell.end_frame
                || staged
                    .project
                    .session_cell(next.track, next.scene)
                    .is_some()
            {
                return Err(Invalid("invalid or occupied console recording destination").into());
            }
            let loop_range = next.repeat().resolve(prior.end_frame, next.end_frame)?;
            last = staged.execute(
                ClipCommand::CreateSessionAudioClip {
                    track: next.track,
                    scene: next.scene,
                    name: name.clone(),
                    asset,
                    source_start: prior.end_frame,
                    source_end: next.end_frame,
                }
                .into(),
            )?;
            let Created::SessionClip(clip) = last else {
                return Err(Invalid("missing recorded clip identity").into());
            };
            // Set the repeat on this unexposed snapshot before staging the
            // next Undo preimage, as for ImportPreparedSessionAudioClip.
            Arc::make_mut(&mut staged.project)
                .apply(ClipCommand::SetSessionAudioClipLoop { clip, loop_range }.into())?;
        }
        self.commit_recorded_steps(staged, last, |_, candidate| prepare(candidate, &[last]))
    }
}

impl CapturedAudioCell {
    fn repeat(self) -> SessionAudioRepeat {
        self.period
            .map_or(SessionAudioRepeat::Source, SessionAudioRepeat::Musical)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{TrackCommand, TrackId};

    const WIDTH: u64 = 27_780;
    const TOTAL: u64 = 16 * WIDTH;

    fn fixture() -> (Editor, TrackId, Vec<SceneId>) {
        let mut setup = Editor::new(Project::new(44_100).unwrap(), 4).unwrap();
        let Created::Track(track) = setup
            .execute(
                TrackCommand::AddTrack {
                    name: "input".into(),
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("track")
        };
        let mut scenes = Vec::new();
        for n in 0..16 {
            let Created::Scene(scene) = setup
                .execute(
                    ClipCommand::AddScene {
                        name: format!("take {n}"),
                    }
                    .into(),
                )
                .unwrap()
            else {
                panic!("scene")
            };
            scenes.push(scene);
        }
        (
            Editor::new(setup.project().clone(), 32).unwrap(),
            track,
            scenes,
        )
    }

    fn import(track: TrackId, scene: SceneId) -> Command {
        ClipCommand::ImportPreparedSessionAudioClip {
            track,
            scene,
            name: "take".into(),
            path: "recording.wav".into(),
            source_sample_rate: 44_100,
            source_frames: TOTAL,
            playback_frames: TOTAL,
            conversion_version: crate::IDENTITY_CONVERSION,
            source_start: 0,
            source_end: TOTAL,
            repeat: SessionAudioRepeat::Source,
        }
        .into()
    }

    #[test]
    fn one_audio_recording_has_independent_cell_history_and_one_asset() {
        let (mut editor, track, scenes) = fixture();
        let period = BeatTime::from_ratio(4, 3).unwrap();
        let mut preparations = 0;
        editor
            .execute_audio_cells_prepared(
                import(track, scenes[15]),
                &scenes[..15]
                    .iter()
                    .enumerate()
                    .map(|(i, &scene)| CapturedAudioCell {
                        track,
                        scene,
                        end_frame: (i as u64 + 1) * WIDTH,
                        period: Some(period),
                    })
                    .collect::<Vec<_>>(),
                |candidate, results| {
                    preparations += 1;
                    assert_eq!(results.len(), 1);
                    let clip = candidate
                        .session_cell(track, scenes[15])
                        .unwrap()
                        .clip_id()
                        .unwrap();
                    assert_eq!(results, &[Created::SessionClip(clip)]);
                    assert_eq!(candidate.session_cells().len(), 16);
                    Ok::<_, Invalid>(())
                },
            )
            .unwrap();
        assert_eq!(preparations, 1);
        let asset = editor.project().assets().next().unwrap().id();
        let ids = scenes
            .iter()
            .enumerate()
            .map(|(i, &scene)| {
                let Some(SessionCellContent::Audio(audio)) =
                    editor.project().session_cell(track, scene)
                else {
                    panic!("audio")
                };
                let cycle = audio.loop_range().unwrap();
                let start = i as u64 * WIDTH;
                assert_eq!(audio.asset(), asset);
                assert_eq!(
                    (audio.source_start(), audio.source_end()),
                    (start, start + WIDTH)
                );
                assert_eq!((cycle.start(), cycle.end()), (start, start + WIDTH));
                assert_eq!(cycle.period(), (i != 15).then_some(period));
                audio.id()
            })
            .collect::<Vec<_>>();
        let after = editor.project().snapshot();
        for left in (0..16).rev() {
            assert!(editor.undo());
            assert_eq!(editor.project().session_cells().len(), left);
            assert!(editor.project().session_cell(track, scenes[left]).is_none());
            assert_eq!(editor.project().assets().count(), usize::from(left > 0));
        }
        assert!(!editor.undo());
        for (i, id) in ids.into_iter().enumerate() {
            assert!(editor.redo());
            assert_eq!(editor.project().session_cells().len(), i + 1);
            assert_eq!(
                editor.project().session_audio_clip(id).unwrap().asset(),
                asset
            );
        }
        assert_eq!(editor.project().snapshot(), after);
    }
    #[test]
    fn audio_intervals_keep_their_own_track_even_in_the_same_scene() {
        let (mut editor, last, scenes) = fixture();
        let Created::Track(other) = editor
            .execute(
                TrackCommand::AddTrack {
                    name: "second input".into(),
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("track")
        };
        let mut earlier = Vec::new();
        for i in 0..15 {
            earlier.push(CapturedAudioCell {
                track: if i % 2 == 0 { other } else { last },
                scene: scenes[i / 2],
                end_frame: WIDTH * (i + 1) as u64,
                period: Some(BeatTime::ONE),
            });
        }
        let result =
            editor.execute_audio_cells_prepared(import(last, scenes[7]), &earlier, |_, _| {
                Ok::<_, Invalid>(())
            });
        assert!(
            result.is_ok(),
            "separate audio destinations collapsed: {result:?}"
        );
        let after = editor.project().snapshot();
        for i in (0..16).rev() {
            let track = if i % 2 == 0 { other } else { last };
            let Some(SessionCellContent::Audio(audio)) =
                editor.project().session_cell(track, scenes[i / 2])
            else {
                panic!("missing interval {i}")
            };
            let start = i as u64 * WIDTH;
            assert_eq!(
                (audio.source_start(), audio.source_end()),
                (start, start + WIDTH)
            );
            assert_eq!(
                audio.loop_range().unwrap().period(),
                (i != 15).then_some(BeatTime::ONE)
            );
            assert!(editor.undo());
            assert!(
                editor
                    .project()
                    .session_cell(track, scenes[i / 2])
                    .is_none()
            );
        }
        for _ in 0..16 {
            assert!(editor.redo());
        }
        assert_eq!(editor.project().snapshot(), after);
    }

    #[test]
    fn an_instrument_or_removed_track_never_receives_an_audio_interval() {
        let (mut editor, last, scenes) = fixture();
        let Created::Track(instrument) = editor
            .execute(
                TrackCommand::InsertTrackWithDevice {
                    name: "keys".into(),
                    before_track: None,
                    slot: crate::TrackDeviceSlot::Instrument,
                    state: crate::test_instrument_state().unwrap(),
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("track")
        };
        for remove in [false, true] {
            if remove {
                assert!(editor.undo());
            }
            let before = editor.project().snapshot();
            let earlier = [
                CapturedAudioCell {
                    track: last,
                    scene: scenes[0],
                    end_frame: WIDTH,
                    period: None,
                },
                CapturedAudioCell {
                    track: instrument,
                    scene: scenes[1],
                    end_frame: 2 * WIDTH,
                    period: None,
                },
            ];
            let result = editor.execute_audio_cells_prepared::<(), Invalid>(
                import(last, scenes[2]),
                &earlier,
                |_, _| panic!("invalid source reached graph preparation"),
            );
            assert!(result.is_err());
            assert_eq!(before, editor.project().snapshot());
        }
        assert!(editor.redo());
        assert!(editor.project().track(instrument).is_some());
    }

    #[test]
    fn invalid_tail_or_refused_graph_keeps_the_undo_preimage_and_redo() {
        let (mut editor, track, scenes) = fixture();
        editor.execute(import(track, scenes[4])).unwrap();
        editor.execute(import(track, scenes[5])).unwrap();
        assert!(editor.undo());
        let before = editor.project().snapshot();
        let first = CapturedAudioCell {
            track,
            scene: scenes[0],
            end_frame: WIDTH,
            period: None,
        };
        let second = CapturedAudioCell {
            track,
            scene: scenes[1],
            end_frame: WIDTH * 2,
            period: Some(BeatTime::ONE),
        };
        let mut ready = 0;
        for (tail, scene) in [
            (second, scenes[4]),
            (second, scenes[0]),
            (
                CapturedAudioCell {
                    end_frame: WIDTH,
                    ..second
                },
                scenes[2],
            ),
            (
                CapturedAudioCell {
                    end_frame: TOTAL + 1,
                    ..second
                },
                scenes[2],
            ),
            (
                CapturedAudioCell {
                    period: Some(BeatTime::ZERO),
                    ..second
                },
                scenes[2],
            ),
            (second, scenes[2]),
        ] {
            let result = editor.execute_audio_cells_prepared(
                import(track, scene),
                &[first, tail],
                |_, _| {
                    ready += 1;
                    Err::<(), _>(Invalid("fixture declined the graph"))
                },
            );
            assert!(result.is_err());
            assert_eq!(editor.project().snapshot(), before);
        }
        assert_eq!(ready, 1);
        assert!(editor.redo());
        assert!(editor.project().session_cell(track, scenes[5]).is_some());
        assert!(editor.undo());
        editor
            .execute_audio_cells_prepared(import(track, scenes[2]), &[first, second], |_, _| {
                Ok::<_, Invalid>(())
            })
            .unwrap();
        assert_eq!(editor.project().session_cells().len(), 4);
        assert!(!editor.redo());
    }
}
