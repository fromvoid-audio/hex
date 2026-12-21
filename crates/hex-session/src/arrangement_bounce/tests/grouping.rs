//! Rendered audio grouping uses the real float WAV render/adoption and finite
//! playback laws, not a synthetic event-flattening oracle.
use super::*;
use hex_project::{AudioViewResizeOperation, ClipFade, TimeRange};
pub(super) fn write_fixture(path: &Path, rate: u32, frames: &[hex_engine::Frame]) {
    use std::io::Write;
    let bytes = (frames.len() * 8) as u32;
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .unwrap();
    for part in [
        b"RIFF".as_slice(),
        &(36 + bytes).to_le_bytes(),
        b"WAVEfmt ",
        &16_u32.to_le_bytes(),
        &3_u16.to_le_bytes(),
        &2_u16.to_le_bytes(),
        &rate.to_le_bytes(),
        &(rate * 8).to_le_bytes(),
        &8_u16.to_le_bytes(),
        &32_u16.to_le_bytes(),
        b"data",
        &bytes.to_le_bytes(),
    ] {
        f.write_all(part).unwrap();
    }
    for frame in frames {
        for sample in frame {
            f.write_all(&sample.to_le_bytes()).unwrap();
        }
    }
}
fn audio_fixture(rate: u32) -> (Folder, Session, TrackId, ClipId, ClipId, Vec<PathBuf>) {
    let folder = Folder::new();
    let mut s = Session::new(rate, 32, 100_000).unwrap();
    let mut track = None;
    let mut clips = Vec::new();
    let mut paths = Vec::new();
    for (i, length) in [64, 48, 37].into_iter().enumerate() {
        let path = folder.0.join(format!("original-{i}.wav"));
        let samples = (0..length)
            .map(|n| {
                let x = ((n as f32 + 1.0) * 0.137).sin() * 0.31;
                [x, x * -0.6]
            })
            .collect::<Vec<_>>();
        write_fixture(&path, rate, &samples);
        let audio = Audio::new(rate, samples).unwrap();
        let prepared = PreparedImport {
            path: path.clone(),
            source_sample_rate: rate,
            source_frames: length as u64,
            conversion_version: hex_project::IDENTITY_CONVERSION,
            source_audio: audio.clone(),
            waveform: waveform::summarize(&audio, length).unwrap().into(),
            audio,
            file_identity: None,
        };
        let (created, _) = s.import_prepared_revision(prepared, None).unwrap();
        let Created::Imported { track: t, clip, .. } = created else {
            panic!()
        };
        let owner = *track.get_or_insert(t);
        s.command(Command::from(hex_project::ClipCommand::MoveClip {
            clip,
            track: owner,
            start: [0, 80, 355][i],
        }))
        .unwrap();
        clips.push(clip);
        paths.push(path);
    }
    let track = track.unwrap();
    let Created::Clip(group) = s
        .command(Command::from(hex_project::ClipCommand::GroupClips(
            clips[..2].to_vec(),
        )))
        .unwrap()
    else {
        panic!()
    };
    s.command(Command::from(
        hex_project::ClipCommand::ResizeAudioClipView {
            clip: group,
            operation: AudioViewResizeOperation::RepeatOuterEnd { project_frame: 333 },
        },
    ))
    .unwrap();
    s.command(Command::from(hex_project::ClipCommand::SetAudioClipGain {
        clip: group,
        millidb: -3111,
    }))
    .unwrap();
    s.command(Command::from(
        hex_project::ClipCommand::SetClipFadeEnvelope {
            clip: group,
            fade: ClipFade::new(333, 0, 17, 23).unwrap(),
        },
    ))
    .unwrap();
    (folder, s, track, group, clips[2], paths)
}
fn close(a: &[hex_engine::Frame], b: &[hex_engine::Frame]) {
    assert_eq!(a.len(), b.len());
    for (i, (a, b)) in a.iter().zip(b).enumerate() {
        for c in 0..2 {
            assert!((a[c] - b[c]).abs() < 2e-6, "frame {i}: {a:?}/{b:?}");
        }
    }
}

#[test]
fn consolidating_a_slipped_audio_clip_preserves_pcm_and_reopens_at_zero() {
    let (folder, mut session, _, source, neighbor, paths) = audio_fixture(48_000);
    let original_files = paths
        .iter()
        .map(|path| fs::read(path).unwrap())
        .collect::<Vec<_>>();
    session
        .command(Command::from(
            hex_project::ClipCommand::ResizeAudioClipView {
                clip: source,
                operation: AudioViewResizeOperation::PlayStart { position: 17 },
            },
        ))
        .unwrap();
    let before = session.project().clone();
    let original = before.clip(source).unwrap();
    let cursor = |project: &hex_project::Project, id| {
        hex_project::AudioViewProjection::new(project.clip(id).unwrap(), project.tempo_map())
            .unwrap()
            .play_start_position()
            .unwrap()
    };
    assert_eq!(cursor(&before, source), Some(17));
    let previous = session.compile_prepared_revision(None).unwrap();
    let samples = pcm(previous.clone(), 440);
    assert!(
        samples[..original.duration() as usize]
            .iter()
            .any(|frame| *frame != [0.0; 2])
    );

    let (Created::Clip(result), prepared) = session
        .command_prepared_revision(
            Command::from(hex_project::ClipCommand::GroupClips(vec![source])),
            Some(&previous),
        )
        .unwrap()
    else {
        panic!("consolidated audio clip");
    };
    let after = session.project().clone();
    let clip = after.clip(result).unwrap();
    assert_eq!(
        (clip.start(), clip.duration()),
        (original.start(), original.duration())
    );
    assert_eq!(cursor(&after, result), Some(0));
    assert!(!clip.looping());
    assert!(after.clip(source).is_none());
    assert_eq!(after.clip(neighbor), before.clip(neighbor));
    assert_eq!(
        after.assets().collect::<Vec<_>>(),
        before.assets().collect::<Vec<_>>()
    );
    assert_eq!(clip.audio_events().sources[0].clip, *original);
    close(&pcm(prepared.clone(), 440), &samples);

    let undone = session
        .undo_prepared_revision(Some(&prepared))
        .unwrap()
        .unwrap();
    let mut restored = session.project().snapshot();
    restored.next_id = before.snapshot().next_id;
    assert_eq!(restored, before.snapshot());
    let redone = session
        .redo_prepared_revision(Some(&undone))
        .unwrap()
        .unwrap();
    assert_eq!(session.project(), &after);
    close(&pcm(redone, 440), &samples);

    let path = folder.0.join("consolidated.hex");
    hex_storage::save_new(&path, session.project()).unwrap();
    let loaded = hex_storage::load(&path).unwrap();
    let audio = loaded
        .assets()
        .map(|asset| {
            let decoded = hex_media::decode_wav_file(
                asset.path(),
                hex_media::Limits::new(1024 * 1024, 100_000),
            )
            .unwrap();
            (asset.id(), decoded)
        })
        .collect();
    let reopened = Session::from_loaded(loaded, 32, 100_000, audio).unwrap();
    assert_eq!(cursor(reopened.project(), result), Some(0));
    close(
        &pcm(reopened.compile_prepared_revision(None).unwrap(), 440),
        &samples,
    );
    for (path, bytes) in paths.iter().zip(original_files) {
        assert_eq!(fs::read(path).unwrap(), bytes);
    }
}

#[test]
fn nested_group_reopens_with_the_same_sound_and_reactivates_its_source() {
    let (folder, mut session, _, group, extra, _) = audio_fixture(48_000);
    let inner_event = session.project().clip(group).unwrap().audio_events().events[1].id;
    let set_active = |active| {
        Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip: group,
            operation: hex_project::AudioEventEdit::SetActive {
                events: vec![inner_event],
                active,
            },
        })
    };
    session.command(set_active(false)).unwrap();
    let muted = pcm(session.compile_prepared_revision(None).unwrap(), 440);
    session.command(set_active(true)).unwrap();
    let active = pcm(session.compile_prepared_revision(None).unwrap(), 440);
    assert_ne!(active, muted);
    session.command(set_active(false)).unwrap();
    let Created::Clip(outer) = session
        .command(Command::from(hex_project::ClipCommand::GroupClips(vec![
            group, extra,
        ])))
        .unwrap()
    else {
        panic!("group")
    };
    close(
        &pcm(session.compile_prepared_revision(None).unwrap(), 440),
        &muted,
    );
    let path = folder.0.join("nested.hex");
    hex_storage::save_new(&path, session.project()).unwrap();
    let loaded = hex_storage::load(&path).unwrap();
    let audio = loaded
        .assets()
        .map(|asset| {
            (
                asset.id(),
                hex_media::decode_wav_file(
                    asset.path(),
                    hex_media::Limits::new(1024 * 1024, 100_000),
                )
                .unwrap(),
            )
        })
        .collect();
    let mut reopened = Session::from_loaded(loaded, 32, 100_000, audio).unwrap();
    close(
        &pcm(reopened.compile_prepared_revision(None).unwrap(), 440),
        &muted,
    );
    let source = reopened
        .project()
        .clip(outer)
        .unwrap()
        .audio_events()
        .sources
        .iter()
        .find(|root| root.clip.has_retained_audio_roots())
        .unwrap()
        .id;
    reopened
        .command(Command::from(hex_project::ClipCommand::EditAudioEvents {
            clip: outer,
            operation: hex_project::AudioEventEdit::SetRetainedPathActive {
                sources: vec![source],
                events: vec![inner_event],
                active: true,
            },
        }))
        .unwrap();
    close(
        &pcm(reopened.compile_prepared_revision(None).unwrap(), 440),
        &active,
    );
    assert!(reopened.undo());
    close(
        &pcm(reopened.compile_prepared_revision(None).unwrap(), 440),
        &muted,
    );
}
#[test]
fn looping_group_render_preserves_partial_edges_direction_gaps_processing_history_and_storage() {
    for rate in [8000, 44100, 48000] {
        for reverse in [false, true] {
            let (folder, mut s, track, group, extra, paths) = audio_fixture(rate);
            if reverse {
                s.command(Command::from(hex_project::ClipCommand::ReverseClips(vec![
                    group,
                ])))
                .unwrap();
            }
            // Track processing must stay live rather than being baked twice.
            s.command(Command::from(hex_project::TrackCommand::Gain {
                track,
                gain: 0.37,
            }))
            .unwrap();
            let state = hex_engine::default_native_device_state_for_class(
                hex_engine::NativeDeviceClass::Effect,
                hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
            )
            .unwrap()
            .with_output_gain_db(-7.0)
            .unwrap();
            s.command(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state,
            }))
            .unwrap();
            let original_files: Vec<_> = paths.iter().map(|p| fs::read(p).unwrap()).collect();
            let before = s.project().snapshot();
            let previous = s.compile_prepared_revision(None).unwrap();
            let expected = pcm(previous.clone(), 440);
            let target = s
                .project()
                .audio_group_render_target(&Command::from(hex_project::ClipCommand::GroupClips(
                    vec![group, extra],
                )))
                .unwrap()
                .unwrap();
            let (Created::Clip(result), prepared) = s
                .bounce_arrangement(
                    target,
                    true,
                    &folder.0,
                    &hex_export::ExportControl::default(),
                    Some(&previous),
                )
                .unwrap()
            else {
                panic!()
            };
            assert!(!s.project().clip(result).unwrap().looping());
            assert_eq!(s.project().clip(result).unwrap().duration(), 392);
            assert_eq!(s.project().track(track).unwrap().devices().len(), 1);
            close(&pcm(prepared.clone(), 440), &expected);
            let after = s.project().snapshot();
            let undone = s.undo_prepared_revision(Some(&prepared)).unwrap().unwrap();
            let mut restored = s.project().snapshot();
            restored.next_id = before.next_id;
            assert_eq!(restored, before);
            close(&pcm(undone.clone(), 440), &expected);
            let redone = s.redo_prepared_revision(Some(&undone)).unwrap().unwrap();
            assert_eq!(s.project().snapshot(), after);
            close(&pcm(redone, 440), &expected);
            let bytes = hex_storage::encode(s.project()).unwrap();
            assert_eq!(hex_storage::decode(&bytes).unwrap().snapshot(), after);
            for (p, raw) in paths.iter().zip(original_files) {
                assert_eq!(fs::read(p).unwrap(), raw);
            }
        }
    }
}
#[test]
fn grouping_time_span_preserves_exterior_fragments_and_cancellation_is_atomic() {
    let (folder, mut s, track, group, _, _) = audio_fixture(48000);
    let range = TimeRange::new(vec![track], 11, 321).unwrap();
    let target = s
        .project()
        .audio_group_render_target(&Command::from(hex_project::ClipCommand::GroupTimeRange(
            range,
        )))
        .unwrap()
        .unwrap();
    let before = s.project().snapshot();
    let history = (s.can_undo(), s.can_redo());
    let previous = s.compile_prepared_revision(None).unwrap();
    let expected = pcm(previous.clone(), 440);
    let control = hex_export::ExportControl::default();
    assert!(control.cancel());
    assert!(
        s.bounce_arrangement(target.clone(), true, &folder.0, &control, Some(&previous))
            .is_err()
    );
    assert_eq!(s.project().snapshot(), before);
    assert_eq!((s.can_undo(), s.can_redo()), history);
    let (Created::Clip(result), prepared) = s
        .bounce_arrangement(
            target,
            true,
            &folder.0,
            &hex_export::ExportControl::default(),
            Some(&previous),
        )
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(
        (
            s.project().clip(result).unwrap().start(),
            s.project().clip(result).unwrap().duration()
        ),
        (11, 310)
    );
    assert!(s.project().clip(group).is_some());
    close(&pcm(prepared, 440), &expected);
}

#[test]
fn grouping_final_preparation_failure_removes_unpublished_render_and_preserves_custody() {
    let (folder, mut s, _, group, extra, paths) = audio_fixture(48000);
    let target = s
        .project()
        .audio_group_render_target(&Command::from(hex_project::ClipCommand::GroupClips(vec![
            group, extra,
        ])))
        .unwrap()
        .unwrap();
    let captured = target.clone();
    let before = s.project().snapshot();
    let resident = s.resident_frames;
    let mut rendered = None;
    let result: Result<(), String> = s.bounce_arrangement_using(
        BounceJobSpec {
            target,
            in_place: true,
            directory: &folder.0,
            control: &hex_export::ExportControl::default(),
        },
        |session, project, _| {
            let waveforms =
                std::cell::RefCell::new(session.audio_clip_waveforms().map_err(|e| e.to_string())?);
            crate::prepare_with_waveforms(
                project,
                &session.media_bank(),
                session.sine_table(),
                None,
                &session.audio_transforms,
                &waveforms,
            )
            .map(Arc::new)
            .map_err(|e| e.to_string())
        },
        |path, revision, _, item, tails, control| {
            assert!(!tails);
            let report = hex_export::render_arrangement_bounce_new(hex_export::BounceSpec {
                path,
                revision,
                resources: None,
                start: item.start,
                frames: item.end - item.start,
                include_tails: tails,
                control,
            })
            .map_err(|e| e.to_string())?;
            rendered = Some(path.to_owned());
            Ok(report.frames)
        },
        |session, prepared, files| {
            session
                .adopt_arrangement_bounce_with(
                    BounceAdoptionInput {
                        target: captured,
                        in_place: true,
                        adoption: hex_project::BounceAdoption::NewTracks,
                        files,
                        prepared: prepared
                            .into_iter()
                            .map(PreparedBounceMedia::Resident)
                            .collect(),
                        previous: None,
                        auto_color_group_tracks: false,
                    },
                    |_| Err::<(), _>(SessionError::Invalid("injected final refusal")),
                )
                .map(|_| ())
                .map_err(|e| e.to_string())
        },
    );
    assert!(result.unwrap_err().contains("injected final refusal"));
    assert!(!rendered.unwrap().exists());
    assert!(paths.iter().all(|p| p.exists()));
    assert_eq!(s.project().snapshot(), before);
    assert_eq!(s.resident_frames, resident);
}

#[test]
fn inactive_group_keeps_latent_audio_and_activation_after_render() {
    let (folder, mut s, _, group, extra, _) = audio_fixture(48000);
    let expected = pcm(s.compile_prepared_revision(None).unwrap(), 440);
    for clip in [group, extra] {
        s.command(Command::from(hex_project::ClipCommand::SetClipActive {
            clip,
            active: false,
        }))
        .unwrap();
    }
    let target = s
        .project()
        .audio_group_render_target(&Command::from(hex_project::ClipCommand::GroupClips(vec![
            group, extra,
        ])))
        .unwrap()
        .unwrap();
    let (Created::Clip(result), revision) = s
        .bounce_arrangement(
            target,
            true,
            &folder.0,
            &hex_export::ExportControl::default(),
            None,
        )
        .unwrap()
    else {
        panic!()
    };
    assert!(!s.project().clip(result).unwrap().active());
    assert!(pcm(revision, 440).iter().all(|f| *f == [0.0; 2]));
    s.command(Command::from(hex_project::ClipCommand::SetClipActive {
        clip: result,
        active: true,
    }))
    .unwrap();
    close(
        &pcm(s.compile_prepared_revision(None).unwrap(), 440),
        &expected,
    );
}

#[test]
fn consolidate_repeated_audio_keeps_its_source_fade_and_history() {
    let (folder, mut s, _, group, _, _) = audio_fixture(48_000);
    let previous = s.compile_prepared_revision(None).unwrap();
    let expected = pcm(previous.clone(), 440);
    let before = s.project().snapshot();
    let count = s.project().assets().count();
    let target = BounceTarget::Consolidate {
        clips: vec![group],
        range: None,
    };
    let (Created::Clip(result), prepared) = s
        .bounce_arrangement(
            target,
            true,
            &folder.0,
            &hex_export::ExportControl::default(),
            Some(&previous),
        )
        .unwrap()
    else {
        panic!("consolidated")
    };
    assert_eq!(s.project().assets().count(), count);
    assert!(s.project().clip(result).unwrap().repeats());
    close(&pcm(prepared.clone(), 440), &expected);
    let after = s.project().snapshot();
    let undone = s.undo_prepared_revision(Some(&prepared)).unwrap().unwrap();
    let mut restored = s.project().snapshot();
    restored.next_id = before.next_id;
    assert_eq!(restored, before);
    let redone = s.redo_prepared_revision(Some(&undone)).unwrap().unwrap();
    close(&pcm(redone, 440), &expected);
    assert_eq!(
        hex_storage::decode(&hex_storage::encode(s.project()).unwrap())
            .unwrap()
            .snapshot(),
        after
    );
}

#[test]
fn consolidate_distinct_fades_across_tempo_keeps_instances_and_pcm() {
    use hex_project::{ClipCommand, Tempo, TrackCommand};
    let (folder, mut s, _, _, clip, _) = audio_fixture(48_000);
    let settings = hex_project::default_audio_warp(
        s.project().clip(clip).unwrap(),
        s.project().tempo_map(),
        hex_project::WarpMode::RePitch,
    )
    .unwrap();
    s.command(Command::from(ClipCommand::SetAudioClipWarp {
        clip,
        settings: Some(settings),
    }))
    .unwrap();
    let Created::Clip(copy) = s
        .command(Command::from(ClipCommand::DuplicateClip(clip)))
        .unwrap()
    else {
        panic!("copy")
    };
    s.command(Command::from(TrackCommand::SetTempoPoint {
        beat: BeatTime::from_ratio(1, 60).unwrap(),
        tempo: Tempo::new(90_000_000).unwrap(),
    }))
    .unwrap();
    let end = s.project().clip(copy).unwrap().start() + s.project().clip(copy).unwrap().duration();
    assert!(end > 429);
    for (id, fade_in, fade_out) in [(clip, 3, 11), (copy, 13, 2)] {
        s.command(Command::from(ClipCommand::SetClipFades {
            clip: id,
            fade_in,
            fade_out,
        }))
        .unwrap();
    }
    let previous = s.compile_prepared_revision(None).unwrap();
    let expected = pcm(previous.clone(), 440);
    let count = s.project().assets().count();
    let target = BounceTarget::Consolidate {
        clips: vec![clip, copy],
        range: None,
    };
    let (Created::Clip(id), prepared) = s
        .bounce_arrangement(
            target,
            true,
            &folder.0,
            &hex_export::ExportControl::default(),
            Some(&previous),
        )
        .unwrap()
    else {
        panic!("consolidated")
    };
    assert_eq!(s.project().assets().count(), count);
    let result = s.project().clip(id).unwrap();
    assert_eq!(result.duration(), end - 355);
    assert_eq!(result.audio_events().sources.len(), 2);
    let waveforms = s.audio_clip_waveforms.borrow();
    let preview = waveforms.get(&id).expect("consolidated waveform");
    assert_eq!(preview.waveform.source_frames() as u64, result.duration());
    for source in &result.audio_events().sources {
        let waveform = preview
            .event_sources
            .as_ref()
            .unwrap()
            .waveform(source.id)
            .unwrap();
        assert_eq!(waveform.source_frames() as u64, source.clip.duration());
    }
    drop(waveforms);
    close(&pcm(prepared, 440), &expected);
    assert_eq!(
        hex_storage::decode(&hex_storage::encode(s.project()).unwrap())
            .unwrap()
            .snapshot(),
        s.project().snapshot()
    );
    let mut current = id;
    let mut reference = expected[..end as usize].to_vec();
    for _ in 0..2 {
        let Created::Clip(next) = s
            .command(Command::from(ClipCommand::DuplicateClip(current)))
            .unwrap()
        else {
            panic!("duplicate")
        };
        reference.extend_from_within(355..);
        let target = BounceTarget::Consolidate {
            clips: vec![next, current],
            range: None,
        };
        assert!(
            s.project()
                .plan_arrangement_bounce(&target, true)
                .unwrap()
                .is_empty(),
            "reconsolidation must not render"
        );
        close(
            &pcm(s.compile_prepared_revision(None).unwrap(), reference.len()),
            &reference,
        );
        let (Created::Clip(joined), revision) = s
            .bounce_arrangement(
                target,
                true,
                &folder.0,
                &hex_export::ExportControl::default(),
                None,
            )
            .unwrap()
        else {
            panic!("joined")
        };
        let clip = s.project().clip(joined).unwrap();
        assert_eq!(s.project().assets().count(), count);
        let sections = clip.audio_sections().unwrap();
        assert_eq!(sections.len(), 2);
        assert!(
            sections
                .iter()
                .all(|root| !root.clip.has_retained_audio_roots())
        );
        assert_eq!(
            s.audio_clip_waveforms.borrow()[&joined]
                .waveform
                .source_frames() as u64,
            clip.duration()
        );
        close(&pcm(revision, reference.len()), &reference);
        current = joined;
    }
    let bytes = hex_storage::encode(s.project()).unwrap();
    assert_eq!(
        hex_storage::decode(&bytes).unwrap().snapshot(),
        s.project().snapshot()
    );
}

#[test]
fn consolidate_identical_faded_copies_renders_only_one_cycle() {
    let (folder, mut s, _, _, clip, _) = audio_fixture(48_000);
    s.command(Command::from(hex_project::ClipCommand::SetClipFades {
        clip,
        fade_in: 7,
        fade_out: 5,
    }))
    .unwrap();
    let Created::Clip(copy) = s
        .command(Command::from(hex_project::ClipCommand::DuplicateClip(clip)))
        .unwrap()
    else {
        panic!("copy")
    };
    let previous = s.compile_prepared_revision(None).unwrap();
    let expected = pcm(previous.clone(), 440);
    let target = BounceTarget::Consolidate {
        clips: vec![clip, copy],
        range: None,
    };
    let (Created::Clip(id), prepared) = s
        .bounce_arrangement(
            target,
            true,
            &folder.0,
            &hex_export::ExportControl::default(),
            Some(&previous),
        )
        .unwrap()
    else {
        panic!("consolidated")
    };
    let result = s.project().clip(id).unwrap();
    assert_eq!((result.source_length(), result.duration()), (37, 74));
    assert!(result.repeats());
    close(&pcm(prepared, 440), &expected);
}

#[test]
fn consolidate_bakes_processed_audio_and_mixed_mutes_into_one_flat_clip_keeping_track_fx_live() {
    let (folder, mut s, track, group, extra, paths) = audio_fixture(48_000);
    let inner_event = s.project().clip(group).unwrap().audio_events().events[1].id;
    // Deactivate one inner audio event AND deactivate `extra`: consolidate must
    // still succeed, baking muted material as silence while preserving live track FX.
    s.command(Command::from(hex_project::ClipCommand::EditAudioEvents {
        clip: group,
        operation: hex_project::AudioEventEdit::SetActive {
            events: vec![inner_event],
            active: false,
        },
    }))
    .unwrap();
    s.command(Command::from(hex_project::ClipCommand::SetClipActive {
        clip: extra,
        active: false,
    }))
    .unwrap();
    s.command(Command::from(hex_project::TrackCommand::Gain {
        track,
        gain: 0.42,
    }))
    .unwrap();
    let state = hex_engine::default_native_device_state_for_class(
        hex_engine::NativeDeviceClass::Effect,
        hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
    )
    .unwrap()
    .with_output_gain_db(-6.0)
    .unwrap();
    s.command(Command::from(hex_project::DeviceCommand::InsertDevice {
        track,
        before: None,
        state,
    }))
    .unwrap();

    let original_files: Vec<_> = paths.iter().map(|p| fs::read(p).unwrap()).collect();
    let before = s.project().snapshot();
    let previous = s.compile_prepared_revision(None).unwrap();
    let expected = pcm(previous.clone(), 440);

    // 1. Consolidate grouped + muted clip into one clean flat clip in place.
    let (Created::Clip(result), prepared) = s
        .bounce_arrangement(
            BounceTarget::Consolidate {
                clips: vec![group, extra],
                range: None,
            },
            true,
            &folder.0,
            &hex_export::ExportControl::default(),
            Some(&previous),
        )
        .unwrap()
    else {
        panic!("consolidated clip");
    };
    let flat = s.project().clip(result).unwrap();
    assert!(!flat.has_retained_audio_roots());
    assert!(!flat.looping());
    assert!(flat.active());
    assert_eq!((flat.start(), flat.duration()), (0, 392));
    assert_eq!(s.project().track(track).unwrap().clips().len(), 1);
    assert_eq!(s.project().track(track).unwrap().devices().len(), 1);
    close(&pcm(prepared.clone(), 440), &expected);

    // 2. Undo/Redo and storage round-trip preserve exact PCM and original files.
    let after = s.project().snapshot();
    let undone = s.undo_prepared_revision(Some(&prepared)).unwrap().unwrap();
    let mut restored = s.project().snapshot();
    restored.next_id = before.next_id;
    assert_eq!(restored, before);
    close(&pcm(undone.clone(), 440), &expected);
    let redone = s.redo_prepared_revision(Some(&undone)).unwrap().unwrap();
    assert_eq!(s.project().snapshot(), after);
    close(&pcm(redone.clone(), 440), &expected);
    let bytes = hex_storage::encode(s.project()).unwrap();
    assert_eq!(hex_storage::decode(&bytes).unwrap().snapshot(), after);

    // 3. Consolidating a single sub-range preserves exterior fragments and exact PCM.
    let range = TimeRange::new(vec![track], 20, 320).unwrap();
    let (Created::Clip(ranged), ranged_rev) = s
        .bounce_arrangement(
            BounceTarget::Consolidate {
                clips: vec![result],
                range: Some(range),
            },
            true,
            &folder.0,
            &hex_export::ExportControl::default(),
            Some(&redone),
        )
        .unwrap()
    else {
        panic!("consolidated range clip");
    };
    let ranged_clip = s.project().clip(ranged).unwrap();
    assert!(!ranged_clip.has_retained_audio_roots());
    assert_eq!((ranged_clip.start(), ranged_clip.duration()), (20, 300));
    assert_eq!(s.project().track(track).unwrap().clips().len(), 3);
    close(&pcm(ranged_rev, 440), &expected);

    for (p, raw) in paths.iter().zip(original_files) {
        assert_eq!(fs::read(p).unwrap(), raw);
    }
}

#[test]
fn consolidate_clip_on_non_last_track_inside_group_preserves_hierarchy() {
    let (folder, mut s, child_a, clip_a, clip_b, _paths) = audio_fixture(48_000);
    let Created::Track(child_b) = s
        .command(Command::from(hex_project::TrackCommand::AddTrack {
            name: "b".into(),
        }))
        .unwrap()
    else {
        panic!("child b");
    };
    let Created::Track(_group) = s
        .command(Command::from(hex_project::TrackCommand::GroupTracks {
            name: "bus".into(),
            tracks: hex_project::TrackSelectionIds::new(&[child_a, child_b]).unwrap(),
        }))
        .unwrap()
    else {
        panic!("group");
    };

    let previous = s.compile_prepared_revision(None).unwrap();
    let expected = pcm(previous.clone(), 440);

    let (Created::Clip(consolidated), prepared) = s
        .bounce_arrangement(
            BounceTarget::Consolidate {
                clips: vec![clip_a, clip_b],
                range: None,
            },
            true,
            &folder.0,
            &hex_export::ExportControl::default(),
            Some(&previous),
        )
        .expect("consolidating clips on a non-last grouped track must succeed")
    else {
        panic!("consolidated clip");
    };
    let clip = s.project().clip(consolidated).unwrap();
    assert_eq!((clip.start(), clip.duration()), (0, 392));
    assert_eq!(s.project().track(child_a).unwrap().clips().len(), 1);
    close(&pcm(prepared, 440), &expected);

    // Clip-render isolation retains only the single target track (detached),
    // never cloning unrelated sibling/group tracks into the render project.
    let target = BounceTarget::Consolidate {
        clips: vec![consolidated],
        range: None,
    };
    let plan = s.project().plan_arrangement_bounce(&target, true).unwrap();
    let iso = super::super::isolated(s.project(), &target, &plan[0], true).unwrap();
    assert_eq!(iso.tracks().len(), 1);
    assert_eq!(iso.tracks()[0].id(), child_a);
    assert_eq!(iso.tracks()[0].parent_group(), None);
}

fn long_sections() -> (
    Folder,
    Session,
    TrackId,
    ClipId,
    Arc<hex_engine::PreparedRevision>,
) {
    use hex_project::{ClipCommand, Tempo, TrackCommand};
    let (folder, mut session, track, _, clip, _) = audio_fixture(48_000);
    let settings = hex_project::default_audio_warp(
        session.project().clip(clip).unwrap(),
        session.project().tempo_map(),
        hex_project::WarpMode::RePitch,
    )
    .unwrap();
    session
        .command(Command::from(ClipCommand::SetAudioClipWarp {
            clip,
            settings: Some(settings),
        }))
        .unwrap();
    session
        .command(Command::from(ClipCommand::ResizeAudioClipView {
            clip,
            operation: AudioViewResizeOperation::RepeatOuterEnd {
                project_frame: 355 + 37 * 20_000_000,
            },
        }))
        .unwrap();
    let Created::Clip(copy) = session
        .command(Command::from(ClipCommand::DuplicateClip(clip)))
        .unwrap()
    else {
        panic!("copy")
    };
    session
        .command(Command::from(TrackCommand::SetTempoPoint {
            beat: BeatTime::ONE,
            tempo: Tempo::new(90_000_000).unwrap(),
        }))
        .unwrap();
    for (clip, fade_in, fade_out) in [(clip, 7, 9), (copy, 19, 13)] {
        session
            .command(Command::from(ClipCommand::SetClipFades {
                clip,
                fade_in,
                fade_out,
            }))
            .unwrap();
    }
    let target = BounceTarget::Consolidate {
        clips: vec![clip, copy],
        range: None,
    };
    let (Created::Clip(id), revision) = session
        .bounce_arrangement(
            target,
            true,
            &folder.0,
            &hex_export::ExportControl::default(),
            None,
        )
        .unwrap()
    else {
        panic!("consolidated")
    };
    (folder, session, track, id, revision)
}

#[test]
fn section_previews_survive_device_insertion_and_paste() {
    use hex_project::{ClipCommand, DeviceCommand};
    let (_folder, mut session, track, id, revision) = long_sections();
    let original = session.audio_clip_waveforms.borrow()[&id].waveform.clone();
    let state = hex_engine::default_native_device_state_for_class(
        hex_engine::NativeDeviceClass::Effect,
        hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
    )
    .unwrap();
    let start = std::time::Instant::now();
    let (_, inserted) = session
        .command_prepared_revision(
            Command::from(DeviceCommand::InsertDevice {
                track,
                before: None,
                state,
            }),
            Some(&revision),
        )
        .unwrap();
    eprintln!("device {:?}", start.elapsed());
    let device_view = session.audio_clip_waveforms.borrow()[&id].waveform.clone();
    let clipboard = Arc::new(session.project().capture_clips(&[id]).unwrap());
    let clip = session.project().clip(id).unwrap();
    let frame = clip.start() + clip.duration();
    let start = std::time::Instant::now();
    let (_, pasted) = session
        .command_prepared_revision(
            Command::from(ClipCommand::PasteClips {
                clipboard,
                track,
                frame,
                insert: false,
            }),
            Some(&inserted),
        )
        .unwrap();
    eprintln!("paste {:?}", start.elapsed());
    let copy = session
        .project()
        .track(track)
        .unwrap()
        .clips()
        .iter()
        .find(|clip| clip.start() == frame)
        .unwrap()
        .id();
    assert!(Arc::ptr_eq(
        &original,
        &session.audio_clip_waveforms.borrow()[&copy].waveform
    ));
    assert!(Arc::ptr_eq(&original, &device_view));
    assert!(Arc::ptr_eq(
        &original,
        &session.audio_clip_waveforms.borrow()[&id].waveform
    ));
    session
        .command_prepared_revision(
            Command::from(ClipCommand::SetClipActive {
                clip: id,
                active: false,
            }),
            Some(&pasted),
        )
        .unwrap();
    let views = session.audio_clip_waveforms.borrow();
    assert_eq!(
        views[&id]
            .waveform
            .bounded_exact_peaks_for_frames(0, 128, 128)
            .unwrap()[0]
            .max,
        0.0
    );
    assert!(
        original
            .bounded_exact_peaks_for_frames(0, 128, 128)
            .unwrap()[0]
            .max
            > 0.1
    );
}

#[test]
fn consolidate_long_sections_keeps_waveforms_through_the_last_repeat() {
    let (_folder, session, _, id, revision) = long_sections();
    let result = session.project().clip(id).unwrap();
    assert!(result.duration() > 1_000_000_000);
    let views = session.audio_clip_waveforms.borrow();
    let view = views.get(&id).expect("long section waveform");
    let end = result.duration() as usize;
    assert_eq!(view.waveform.source_frames(), end);
    assert!(view.waveform.peaks_for_frames(end - 128, end).unwrap()[0].max > 0.1);
    let mut renderer = hex_engine::Renderer::new(revision.arrangement());
    renderer.seek(result.start() + result.duration() - 1);
    renderer.play();
    let mut last = [[0.0; 2]];
    renderer.render(&mut last).unwrap();
    assert_eq!(
        view.waveform
            .bounded_exact_peaks_for_frames(end - 1, end, 1)
            .unwrap()[0]
            .max,
        last[0][0]
    );
    let sources = view.event_sources.as_ref().unwrap();
    for root in result.audio_sections().unwrap() {
        let w = sources.waveform(root.id).unwrap();
        let n = root.clip.duration() as usize;
        assert_eq!(w.source_frames(), n);
        for at in [0, n / 2, n - 128] {
            let peaks = w.peaks_for_frames(at, at + 128).unwrap();
            assert!(peaks[0].min < -0.1 && peaks[0].max > 0.1, "{at} {peaks:?}");
        }
    }
}

fn faded_copies(count: u64) -> (Folder, Session, BounceTarget, u64) {
    let (folder, mut session, track, _, source, _) = audio_fixture(48_000);
    let template = session.project().clip(source).unwrap().retained_snapshot();
    let mut snapshot = session.project().snapshot();
    let clips = snapshot.tracks[0].audio_clips_mut().unwrap();
    let length = template.duration;
    clips.clear();
    for i in 0..count {
        let mut clip = template.clone();
        clip.id = snapshot.next_id;
        snapshot.next_id += 1;
        clip.start = i * length;
        clip.fade = ClipFade::new(length, 0, i % 3 + 1, 3).unwrap();
        clips.push(clip);
    }
    session.editor =
        hex_project::Editor::new(hex_project::Project::from_snapshot(snapshot).unwrap(), 8)
            .unwrap();
    let clips = session
        .project()
        .track(track)
        .unwrap()
        .clips()
        .iter()
        .map(|c| c.id())
        .collect();
    let target = BounceTarget::Consolidate { clips, range: None };
    (folder, session, target, length)
}

#[test]
fn consolidate_more_than_an_event_table_of_faded_copies() {
    use hex_engine::audio_transform::FrameFadePreview;
    let count = hex_project::MAX_AUDIO_EVENTS as u64 + 1;
    let (folder, mut session, target, _) = faded_copies(count);
    let before = session.project().snapshot();
    let path = folder.0.join("earlier.hex");
    let original = hex_storage::encode(session.project()).unwrap();
    fs::write(&path, &original).unwrap();
    let (prior, token) = hex_storage::load_with_token(&path).unwrap();
    assert_eq!(prior.snapshot(), before);
    assert!(!token.requires_schema_upgrade_for(&prior));
    assert!(
        session
            .project()
            .plan_arrangement_bounce(&target, true)
            .unwrap()
            .is_empty(),
        "expected shared sections without a render"
    );
    let (Created::Clip(id), prepared) = session
        .bounce_arrangement(
            target,
            true,
            &folder.0,
            &hex_export::ExportControl::default(),
            None,
        )
        .unwrap()
    else {
        panic!("consolidated")
    };
    let project = session.project();
    let clip = project.clip(id).unwrap();
    assert_eq!(clip.audio_sections().unwrap().len() as u64, count);
    assert_eq!(project.assets().count(), before.assets.len());
    let preview = FrameFadePreview::with_grouped_sources(
        clip,
        project.tempo_map(),
        project.asset(clip.asset()).unwrap(),
        Default::default(),
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        preview
            .root_sample(clip.duration() - 2)
            .unwrap()
            .unwrap()
            .source_id(),
        count
    );
    assert!(preview.event(count).is_some());
    let views = session.audio_clip_waveforms.borrow();
    let waveform = &views[&id].waveform;
    let end = clip.duration() as usize;
    assert!(waveform.peaks_for_frames(end - 16, end).unwrap()[0].min < -0.1);
    drop(views);
    let after = project.snapshot();
    assert!(token.requires_schema_upgrade_for(project));
    assert_eq!(fs::read(path).unwrap(), original);
    let bytes = hex_storage::encode(project).unwrap();
    assert_eq!(hex_storage::decode(&bytes).unwrap().snapshot(), after);
    let mut doc: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(doc["version"], 173);
    doc["version"] = 172.into();
    assert!(hex_storage::decode(&serde_json::to_vec(&doc).unwrap()).is_err());
    doc["capabilities"]
        .as_array_mut()
        .unwrap()
        .retain(|v| v != "audio_loop_sections");
    assert!(hex_storage::decode(&serde_json::to_vec(&doc).unwrap()).is_err());
    let undone = session
        .undo_prepared_revision(Some(&prepared))
        .unwrap()
        .unwrap();
    let mut restored = session.project().snapshot();
    restored.next_id = before.next_id;
    assert_eq!(restored, before);
    session
        .redo_prepared_revision(Some(&undone))
        .unwrap()
        .unwrap();
    assert_eq!(session.project().snapshot(), after);
}

#[test]
fn consolidated_loops_share_clip_capacity_across_tracks() {
    let count = hex_project::MAX_CLIPS / 2 + 1;
    let (folder, mut session, target, length) = faded_copies(count as u64);
    session
        .editor
        .execute(Command::from(
            hex_project::ClipCommand::CommitArrangementBounce {
                target,
                in_place: true,
                adoption: hex_project::BounceAdoption::NewTracks,
                files: Vec::new(),
            },
        ))
        .unwrap();
    let prior = session.project();
    assert_eq!(hex_storage::schema_version_for(prior), 173);
    let token = hex_storage::save_new_with_token(folder.0.join("single.hex"), prior).unwrap();
    let mut snapshot = prior.snapshot();
    let mut copy = snapshot.tracks[0].audio_clips_mut().unwrap()[0].clone();
    copy.id = snapshot.next_id;
    snapshot.next_id += 1;
    snapshot.tracks[1].audio_clips_mut().unwrap().push(copy);
    let project = hex_project::Project::from_snapshot(snapshot).expect("two consolidated clips");
    assert_eq!(
        project
            .tracks()
            .iter()
            .flat_map(|track| track.clips())
            .count(),
        2
    );
    let bytes = hex_storage::encode(&project).unwrap();
    assert_eq!(hex_storage::schema_version_for(&project), 174);
    assert!(token.requires_schema_upgrade_for(&project));
    let reopened = hex_storage::decode(&bytes).unwrap();
    assert_eq!(reopened.snapshot(), project.snapshot());
    session.editor = hex_project::Editor::new(reopened, 2).unwrap();
    let revision = session.compile_prepared_revision(None).unwrap();
    let end = count as u64 * length;
    let mut renderer = hex_engine::Renderer::new(revision.arrangement());
    renderer.seek(end - 16);
    renderer.play();
    let mut output = [[0.0; 2]; 16];
    renderer.render(&mut output).unwrap();
    // A single copy peaks at 0.31. Both tracks must reach the last pass.
    assert!(output.iter().any(|frame| frame[0].abs() > 0.5));
    let views = session.audio_clip_waveforms.borrow();
    for clip in session.project().tracks().iter().flat_map(|t| t.clips()) {
        assert_eq!(clip.audio_sections().unwrap().len(), count);
        assert_eq!(views[&clip.id()].waveform.source_frames(), end as usize);
    }
}

fn commit_consolidation(target: BounceTarget) -> Command {
    Command::from(hex_project::ClipCommand::CommitArrangementBounce {
        target,
        in_place: true,
        adoption: hex_project::BounceAdoption::NewTracks,
        files: Vec::new(),
    })
}

#[test]
fn reconsolidate_independent_batches_and_an_unconsolidated_tail() {
    let (_folder, mut session, target, length) = faded_copies(6);
    let BounceTarget::Consolidate { clips, .. } = target else {
        panic!("selection")
    };
    let expected = pcm(
        session.compile_prepared_revision(None).unwrap(),
        6 * length as usize,
    );
    let mut batches = Vec::new();
    for ids in [&clips[..2], &clips[2..5]] {
        let Created::Clip(id) = session
            .editor
            .execute(commit_consolidation(BounceTarget::Consolidate {
                clips: ids.to_vec(),
                range: None,
            }))
            .unwrap()
        else {
            panic!("batch")
        };
        batches.push(id);
    }
    batches.push(clips[5]);
    let before = session.project().snapshot();
    let Created::Clip(id) = session
        .editor
        .execute(commit_consolidation(BounceTarget::Consolidate {
            clips: batches,
            range: None,
        }))
        .unwrap()
    else {
        panic!("combined")
    };
    assert_eq!(
        session
            .project()
            .clip(id)
            .unwrap()
            .audio_sections()
            .unwrap()
            .len(),
        6
    );
    let after = session.project().snapshot();
    assert!(session.editor.undo());
    let mut restored = session.project().snapshot();
    restored.next_id = before.next_id;
    assert_eq!(restored, before);
    assert!(session.editor.redo());
    assert_eq!(session.project().snapshot(), after);
    close(
        &pcm(
            session.compile_prepared_revision(None).unwrap(),
            expected.len(),
        ),
        &expected,
    );
}

#[test]
fn reconsolidate_large_batches_without_a_render() {
    use hex_project::ClipCommand;
    let count = hex_project::MAX_CLIPS / 2 + 1;
    let (_folder, mut session, target, _) = faded_copies(count as u64);
    let editor = &mut session.editor;
    let Created::Clip(first) = editor.execute(commit_consolidation(target)).unwrap() else {
        panic!("first")
    };
    let Created::Clip(copy) = editor
        .execute(Command::from(ClipCommand::DuplicateClip(first)))
        .unwrap()
    else {
        panic!("copy")
    };
    // A changed pass still needs independent sections.
    let mut snapshot = editor.project().snapshot();
    let edit = snapshot.tracks[0].audio_clips_mut().unwrap()[1]
        .edit
        .as_mut()
        .unwrap();
    let events = std::sync::Arc::make_mut(&mut edit.domain)
        .events
        .as_mut()
        .unwrap();
    let root = &mut std::sync::Arc::make_mut(events).sources[0];
    let mut leaf = root.clip.retained_snapshot();
    leaf.fade = ClipFade::new(leaf.duration, 0, 9, 7).unwrap();
    *root =
        hex_project::RetainedAudioRoot::from_snapshot(root.id, leaf, root.tempo.clone()).unwrap();
    *editor = hex_project::Editor::new(hex_project::Project::from_snapshot(snapshot).unwrap(), 8)
        .unwrap();
    let before = editor.project().snapshot();
    let Created::Clip(id) = editor
        .execute(commit_consolidation(BounceTarget::Consolidate {
            clips: vec![first, copy],
            range: None,
        }))
        .unwrap()
    else {
        panic!("joined")
    };
    let project = editor.project();
    assert_eq!(project.tracks()[0].clips().len(), 1);
    assert_eq!(
        project.clip(id).unwrap().audio_sections().unwrap().len(),
        count * 2
    );
    assert_eq!(project.assets().count(), before.assets.len());
    assert_eq!(hex_storage::schema_version_for(project), 175);
    let bytes = hex_storage::encode(project).unwrap();
    assert_eq!(
        hex_storage::decode(&bytes).unwrap().snapshot(),
        project.snapshot()
    );
    let older =
        String::from_utf8(bytes)
            .unwrap()
            .replacen(r#""version":175"#, r#""version":174"#, 1);
    assert!(hex_storage::decode(older.as_bytes()).is_err());
}

#[test]
fn reconsolidate_large_program_requires_repeat_support() {
    let count = hex_project::MAX_AUDIO_EVENTS + 1;
    let (_folder, mut session, target, _) = faded_copies(count as u64);
    let editor = &mut session.editor;
    let Created::Clip(first) = editor.execute(commit_consolidation(target)).unwrap() else {
        panic!("first")
    };
    let original = hex_storage::encode(editor.project()).unwrap();
    *editor = hex_project::Editor::new(hex_storage::decode(&original).unwrap(), 8).unwrap();
    let Created::Clip(copy) = editor
        .execute(Command::from(hex_project::ClipCommand::DuplicateClip(
            first,
        )))
        .unwrap()
    else {
        panic!("copy")
    };
    let Created::Clip(id) = editor
        .execute(commit_consolidation(BounceTarget::Consolidate {
            clips: vec![first, copy],
            range: None,
        }))
        .unwrap()
    else {
        panic!("joined")
    };
    let project = editor.project();
    assert_eq!(
        project.clip(id).unwrap().audio_sections().unwrap().len(),
        count
    );
    assert_eq!(hex_storage::schema_version_for(project), 176);
    let bytes = hex_storage::encode(project).unwrap();
    assert!(bytes.len() < original.len() + 1024);
    assert_eq!(
        hex_storage::decode(&bytes).unwrap().snapshot(),
        project.snapshot()
    );
    let older =
        String::from_utf8(bytes)
            .unwrap()
            .replacen(r#""version":176"#, r#""version":175"#, 1);
    assert!(hex_storage::decode(older.as_bytes()).is_err());
}

#[test]
fn reconsolidate_instances_whole_program() {
    let (_folder, mut session, target, length) = faded_copies(4);
    let Created::Clip(mut id) = session
        .editor
        .execute(commit_consolidation(target))
        .unwrap()
    else {
        panic!("first")
    };
    let baseline = hex_storage::encode(session.project()).unwrap().len();
    let period = length * 4;
    let expected = pcm(
        session.compile_prepared_revision(None).unwrap(),
        period as usize,
    );
    for _ in 0..20 {
        let Created::Clip(copy) = session
            .editor
            .execute(Command::from(hex_project::ClipCommand::DuplicateClip(id)))
            .unwrap()
        else {
            panic!("copy")
        };
        let Created::Clip(joined) = session
            .editor
            .execute(commit_consolidation(BounceTarget::Consolidate {
                clips: vec![id, copy],
                range: None,
            }))
            .unwrap()
        else {
            panic!("join")
        };
        id = joined;
        assert_eq!(
            session
                .project()
                .clip(id)
                .unwrap()
                .audio_sections()
                .unwrap()
                .len(),
            4
        );
    }
    let project = session.project();
    let total = period << 20;
    assert_eq!(project.tracks()[0].clips().len(), 1);
    assert_eq!(project.clip(id).unwrap().duration(), total);
    let bytes = hex_storage::encode(project).unwrap();
    assert!(bytes.len() < baseline + 1024);
    assert_eq!(
        hex_storage::decode(&bytes).unwrap().snapshot(),
        project.snapshot()
    );
    let revision = session.compile_prepared_revision(None).unwrap();
    let mut renderer = hex_engine::Renderer::new(revision.arrangement());
    let waveforms = session.audio_clip_waveforms.borrow();
    let waveform = &waveforms[&id].waveform;
    let end = total as usize;
    assert_eq!(waveform.source_frames(), end);
    assert!(waveform.peaks_for_frames(end - 16, end).unwrap()[0].min < -0.1);
    renderer.seek(total - period);
    renderer.play();
    let mut actual = vec![[0.0; 2]; period as usize];
    renderer.render(&mut actual).unwrap();
    close(&actual, &expected);
}
