use super::*;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
pub(super) fn fixture(
    streamed: bool,
    nonneutral: bool,
    clips: usize,
) -> (hex_project::Project, OwnedAudioInputs, AudioSourceToken) {
    let (p, b) = super::tests::fixture(clips);
    let mut snapshot = p.snapshot();
    if nonneutral {
        for c in snapshot.tracks[0].audio_clips_mut().unwrap() {
            c.source_offset = 1;
            c.source_length = 4;
            c.looping = true;
            c.source_phase = 2;
            c.fade = hex_project::ClipFade::new(c.duration, 0, 2, 2).unwrap();
        }
    }
    let p = hex_project::Project::from_snapshot(snapshot).unwrap();
    let asset = p.assets().next().unwrap().id();
    let b = if streamed {
        let reservation = b.reservation;
        let m = crate::StreamedSourceMetadata::new(
            crate::StreamSourceKey::new(11, asset),
            48000,
            48000,
            8,
            8,
            hex_project::IDENTITY_CONVERSION,
            [9; 32],
        )
        .unwrap();
        OwnedAudioInputs::try_new(
            vec![(asset, OwnedAudioSource::try_streamed(m).ok().unwrap())],
            reservation,
        )
        .ok()
        .unwrap()
    } else {
        b
    };
    let token = b.source_token(asset).unwrap();
    (p, b, token)
}
fn begin(
    c: &mut AudioPreparationCustody,
    p: &hex_project::Project,
    b: OwnedAudioInputs,
) -> Result<AudioPreparationToken, Box<AudioArrangementRefusal>> {
    c.begin_input_on_control(AudioArrangementInput::new(p, 11, b).with_audio_clip_inventory())
}

#[test]
fn repitch_owner_binds_trimmed_arrangement_without_resident_pcm() {
    if !super::session_source_tests::supported("arrangement_repitch_bank") {
        return;
    }
    use hex_project::{Command, Created, Editor, Project, WarpMode, default_audio_warp};
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Imported { clip, asset, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "warp".into(),
            path: "warp.wav".into(),
            sample_rate: 48_000,
            frames: 8_000,
        }))
        .unwrap()
    else {
        panic!("fixture")
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::SetClipFades {
            clip,
            fade_in: 0,
            fade_out: 0,
        }))
        .unwrap();
    let warp = default_audio_warp(
        editor.project().clip(clip).unwrap(),
        editor.project().tempo_map(),
        WarpMode::RePitch,
    )
    .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipWarp {
            clip,
            settings: Some(warp),
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::TrimClipEdge {
            clip,
            edge: hex_project::TrimEdge::Left,
            frame: 1_000,
        }))
        .unwrap();
    let project = editor.project();
    let edit = project.clip(clip).unwrap().audio_edit().unwrap();
    let (_, _, view_start, view_end) = edit.projected_domain(project.tempo_map()).unwrap();
    let raw = crate::StreamedSourceMetadata::new(
        crate::StreamSourceKey::new(11, asset),
        48_000,
        48_000,
        8_000,
        8_000,
        hex_project::IDENTITY_CONVERSION,
        [7; 32],
    )
    .unwrap();
    let (map, law) = crate::audio_transform::streamed_repitch_map(
        edit,
        project.tempo_map(),
        8_000,
        &std::sync::atomic::AtomicBool::new(false),
    )
    .unwrap();
    let derived = raw.with_repitch(&map, law).unwrap();
    let quote = crate::AudioCandidateReservationQuote::for_project_with_pitched_streams(
        project,
        2,
        &[raw.clone(), derived.clone()],
    )
    .unwrap();
    assert_eq!(quote.prepared_pcm_frames, 0);
    assert!(
        quote.compiler_workspace_bytes
            >= crate::audio_transform::native_metadata_workspace_bytes().unwrap()
    );
    let mut candidate = crate::AudioCandidatePreparation::try_new_on_control(
        2,
        quote.storage_reservation(4096).unwrap(),
    )
    .unwrap();
    candidate
        .add_streamed_source_on_control(raw.clone())
        .unwrap();
    candidate
        .add_repitch_streamed_source_on_control(derived.clone())
        .unwrap();
    candidate
        .prepare_on_control(
            project,
            11,
            AudioSourceContext {
                project_generation: 2,
                editor_revision: 8,
            },
        )
        .unwrap();
    assert_eq!(candidate.resident_pcm_capacity_frames().unwrap(), 0);
    candidate.cleanup_on_control().unwrap();
    let wrong_map = hex_warp::TimeMap::new(
        vec![
            hex_warp::MapSegment {
                output_start: 0,
                output_end: 4_000,
                source_start_q32: 0,
                source_end_q32: 3_000_i128 << 32,
            },
            hex_warp::MapSegment {
                output_start: 4_000,
                output_end: 8_000,
                source_start_q32: 3_000_i128 << 32,
                source_end_q32: 8_000_i128 << 32,
            },
        ],
        8_000,
    )
    .unwrap();
    let wrong = raw.with_repitch(&wrong_map, law).unwrap();
    let wrong_quote = crate::AudioCandidateReservationQuote::for_project_with_pitched_streams(
        project,
        2,
        &[raw.clone(), wrong.clone()],
    )
    .unwrap();
    assert!(wrong_quote.prepared_pcm_frames > 0);
    let wrong_bank = OwnedAudioInputs::try_new_with_derived(
        vec![
            (
                asset,
                OwnedAudioSource::try_streamed(raw.clone()).ok().unwrap(),
            ),
            (
                asset,
                OwnedAudioSource::try_repitch_streamed(wrong).ok().unwrap(),
            ),
        ],
        wrong_quote.storage_reservation(4096).unwrap(),
    )
    .ok()
    .unwrap();
    let mut wrong_custody = AudioPreparationCustody::try_new_on_control().unwrap();
    assert!(begin(&mut wrong_custody, project, wrong_bank).is_err());
    let reservation = quote.storage_reservation(4096).unwrap();
    let bank = OwnedAudioInputs::try_new_with_derived(
        vec![
            (
                asset,
                OwnedAudioSource::try_streamed(raw.clone()).ok().unwrap(),
            ),
            (
                asset,
                OwnedAudioSource::try_repitch_streamed(derived.clone())
                    .ok()
                    .unwrap(),
            ),
        ],
        reservation,
    )
    .ok()
    .unwrap();
    let mut custody = AudioPreparationCustody::try_new_on_control().unwrap();
    let token = begin(&mut custody, project, bank).ok().unwrap();
    let compiled = custody.arrangement_clips.clips().next().unwrap();
    assert_eq!(
        compiled
            .metadata
            .as_ref()
            .unwrap()
            .streamed
            .as_deref()
            .unwrap(),
        &derived
    );
    assert_eq!(compiled.source_offset as u64, view_start);
    assert_eq!(compiled.source_length as u64, view_end - view_start);
    assert_eq!(custody.resident_pcm_capacity_frames().unwrap(), 0);
    assert!(custody.cancel(&token));
    custody.cleanup_on_control();
    assert!(custody.recover_on_control(&token).is_some());
}

#[test]
fn long_plain_pitch_uses_its_verified_stream_and_keeps_raw_clip() {
    if !super::session_source_tests::supported("arrangement_long_pitch") {
        return;
    }
    use hex_project::{Command, Created, Editor, Project, WarpResampler};
    const FRAMES: u64 = 20_000_000;
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Imported { clip, asset, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "long".into(),
            path: "long.wav".into(),
            sample_rate: 48_000,
            frames: FRAMES,
        }))
        .unwrap()
    else {
        panic!("fixture")
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::SetClipFades {
            clip,
            fade_in: 0,
            fade_out: 0,
        }))
        .unwrap();
    let Created::Clip(pitched_clip) = editor
        .execute(Command::from(hex_project::ClipCommand::DuplicateClip(clip)))
        .unwrap()
    else {
        panic!("duplicate")
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipPitch {
            clip: pitched_clip,
            cents: 700,
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::SetClipFades {
            clip: pitched_clip,
            fade_in: 1000,
            fade_out: 2000,
        }))
        .unwrap();
    let project = editor.project();
    let raw = crate::StreamedSourceMetadata::new(
        crate::StreamSourceKey::new(11, asset),
        48_000,
        48_000,
        FRAMES,
        FRAMES,
        hex_project::IDENTITY_CONVERSION,
        [7; 32],
    )
    .unwrap();
    let pitched = raw.with_plain_pitch(700, WarpResampler::V2).unwrap();
    assert!(crate::AudioCandidateReservationQuote::for_project(project, 2).is_err());
    assert!(
        crate::AudioCandidateReservationQuote::for_project_with_pitched_streams(
            project,
            2,
            std::slice::from_ref(&raw)
        )
        .is_err()
    );
    let foreign = crate::StreamedSourceMetadata::new(
        raw.key(),
        48_000,
        48_000,
        FRAMES,
        FRAMES,
        hex_project::IDENTITY_CONVERSION,
        [8; 32],
    )
    .unwrap()
    .with_plain_pitch(700, WarpResampler::V2)
    .unwrap();
    assert!(
        crate::AudioCandidateReservationQuote::for_project_with_pitched_streams(
            project,
            2,
            &[raw.clone(), foreign]
        )
        .is_err()
    );
    let quote = crate::AudioCandidateReservationQuote::for_project_with_pitched_streams(
        project,
        2,
        &[raw.clone(), pitched.clone()],
    )
    .unwrap();
    assert_eq!(quote.prepared_pcm_frames, 0);
    let limits = quote.storage_reservation(4096).unwrap();
    let mut candidate = crate::AudioCandidatePreparation::try_new_on_control(2, limits).unwrap();
    candidate
        .add_streamed_source_on_control(raw.clone())
        .unwrap();
    candidate
        .add_pitched_streamed_source_on_control(pitched.clone())
        .unwrap();
    candidate
        .prepare_on_control(
            project,
            11,
            AudioSourceContext {
                project_generation: 2,
                editor_revision: 8,
            },
        )
        .unwrap();
    assert_eq!(candidate.resident_pcm_capacity_frames().unwrap(), 0);
    candidate.cleanup_on_control().unwrap();
    let (_, original, _) = fixture(false, false, 1);
    let reservation = original.reservation;
    let resident = OwnedAudioInputs::try_new(
        vec![(
            asset,
            OwnedAudioSource::try_resident(48_000, vec![[0.0; 2]; 8])
                .ok()
                .unwrap(),
        )],
        reservation,
    )
    .ok()
    .unwrap();
    let mut resident_custody = AudioPreparationCustody::try_new_on_control().unwrap();
    assert!(begin(&mut resident_custody, project, resident).is_err());
    let missing = OwnedAudioInputs::try_new(
        vec![(
            asset,
            OwnedAudioSource::try_streamed(raw.clone()).ok().unwrap(),
        )],
        reservation,
    )
    .ok()
    .unwrap();
    let mut custody = AudioPreparationCustody::try_new_on_control().unwrap();
    assert!(begin(&mut custody, project, missing).is_err());
    let bank = OwnedAudioInputs::try_new_with_pitched(
        vec![
            (
                asset,
                OwnedAudioSource::try_streamed(raw.clone()).ok().unwrap(),
            ),
            (
                asset,
                OwnedAudioSource::try_pitched_streamed(pitched.clone())
                    .ok()
                    .unwrap(),
            ),
        ],
        reservation,
    )
    .ok()
    .unwrap();
    let mut custody = AudioPreparationCustody::try_new_on_control().unwrap();
    let token = begin(&mut custody, project, bank).ok().unwrap();
    let streams: Vec<_> = custody
        .arrangement_clips
        .clips()
        .map(|clip| {
            clip.metadata
                .as_ref()
                .unwrap()
                .streamed
                .as_deref()
                .unwrap()
                .key()
        })
        .collect();
    assert_eq!(streams, vec![raw.key(), pitched.key()]);
    let prepared: Vec<_> = custody.arrangement_clips.clips().collect();
    assert_eq!(
        prepared[1].metadata.as_ref().unwrap().fade,
        Some(project.clip(pitched_clip).unwrap().retained_fade())
    );
    assert!(custody.cancel(&token));
    custody.cleanup_on_control();
    assert!(custody.recover_on_control(&token).is_some());
}

#[test]
fn raw_clip_keeps_raw_source_when_pitch_owner_shares_its_asset() {
    if !super::session_source_tests::supported("arrangement_pitch_bank") {
        return;
    }
    let (project, original, _) = fixture(true, false, 1);
    let asset = project.assets().next().unwrap().id();
    let SourceKind::Streamed(raw) = &original.sources[0].1.kind else {
        panic!("stream fixture")
    };
    let raw = raw.arc().as_ref().clone();
    let pitched = raw
        .with_plain_pitch(700, hex_project::WarpResampler::V2)
        .unwrap();
    let reservation = original.reservation;
    drop(original);
    let bank = OwnedAudioInputs::try_new_with_pitched(
        vec![
            (
                asset,
                OwnedAudioSource::try_streamed(raw.clone()).ok().unwrap(),
            ),
            (
                asset,
                OwnedAudioSource::try_pitched_streamed(pitched.clone())
                    .ok()
                    .unwrap(),
            ),
        ],
        reservation,
    )
    .ok()
    .unwrap();
    let mut custody = AudioPreparationCustody::try_new_on_control().unwrap();
    let token = begin(&mut custody, &project, bank).ok().unwrap();
    let clip = custody.arrangement_clips.clips().next().unwrap();
    assert_eq!(
        clip.metadata.as_ref().unwrap().streamed.as_deref(),
        Some(&raw)
    );
    assert!(custody.cancel(&token));
    custody.cleanup_on_control();
    let bank = custody.recover_on_control(&token).unwrap();
    let raw_token = bank.source_token(asset).unwrap();
    let pitch_token = bank.pitched_source_token(pitched.key()).unwrap();
    assert_eq!(
        bank.source_view(&raw_token).unwrap().streamed_metadata(),
        Some(&raw)
    );
    assert_eq!(
        bank.source_view(&pitch_token).unwrap().streamed_metadata(),
        Some(&pitched)
    );
}

#[test]
fn long_plain_reverse_uses_exact_raw_region_and_refuses_mismatched_sources() {
    if !super::session_source_tests::supported("arrangement_long_reverse") {
        return;
    }
    use hex_project::{Command, Created, Editor, Project, TrimEdge};

    const FRAMES: u64 = 20_000_000;
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Imported { clip, asset, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "reverse".into(),
            path: "reverse.wav".into(),
            sample_rate: 48_000,
            frames: FRAMES,
        }))
        .unwrap()
    else {
        panic!("audio fixture");
    };
    editor
        .execute(Command::from(hex_project::ClipCommand::SetClipFades {
            clip,
            fade_in: 0,
            fade_out: 0,
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::TrimClipEdge {
            clip,
            edge: TrimEdge::Left,
            frame: 1_000,
        }))
        .unwrap();
    editor
        .execute(Command::from(hex_project::ClipCommand::ReverseClips(vec![
            clip,
        ])))
        .unwrap();
    let project = editor.project();
    let key = crate::StreamSourceKey::new(11, asset);
    let raw = crate::StreamedSourceMetadata::new(
        key,
        48_000,
        48_000,
        FRAMES,
        FRAMES,
        hex_project::IDENTITY_CONVERSION,
        [9; 32],
    )
    .unwrap();
    let wrong_source = crate::StreamedSourceMetadata::new(
        key,
        24_000,
        48_000,
        FRAMES / 2,
        FRAMES,
        hex_project::SINC_CONVERSION_V2,
        [9; 32],
    )
    .unwrap();
    let pitched = raw
        .with_plain_pitch(700, hex_project::WarpResampler::V2)
        .unwrap();
    let quote = |sources: &[crate::StreamedSourceMetadata]| {
        crate::AudioCandidateReservationQuote::for_project_with_pitched_streams(
            project,
            sources.len(),
            sources,
        )
    };
    assert!(quote(std::slice::from_ref(&wrong_source)).is_err());
    assert!(quote(std::slice::from_ref(&pitched)).is_err());
    let quote = quote(&[raw.clone(), pitched.clone()]).unwrap();
    assert_eq!(quote.prepared_pcm_frames, 0);
    let reservation = quote.storage_reservation(4096).unwrap();
    let wrong_bank = OwnedAudioInputs::try_new(
        vec![(
            asset,
            OwnedAudioSource::try_streamed(wrong_source).ok().unwrap(),
        )],
        reservation,
    )
    .ok()
    .unwrap();
    let mut custody = AudioPreparationCustody::try_new_on_control().unwrap();
    assert!(begin(&mut custody, project, wrong_bank).is_err());

    let bank = OwnedAudioInputs::try_new_with_pitched(
        vec![
            (
                asset,
                OwnedAudioSource::try_streamed(raw.clone()).ok().unwrap(),
            ),
            (
                asset,
                OwnedAudioSource::try_pitched_streamed(pitched)
                    .ok()
                    .unwrap(),
            ),
        ],
        reservation,
    )
    .ok()
    .unwrap();
    let token = begin(&mut custody, project, bank).ok().unwrap();
    let clip = custody.arrangement_clips.clips().next().unwrap();
    let metadata = clip.metadata.as_ref().unwrap();
    assert!(metadata.reversed);
    assert_eq!(metadata.streamed.as_deref(), Some(&raw));
    assert!(clip.audio.is_none());
    assert_eq!(clip.source_offset, 1_000);
    assert_eq!(clip.source_length as u64, FRAMES - 1_000);
    assert!(custody.cancel(&token));
    custody.cleanup_on_control();
    assert!(custody.recover_on_control(&token).is_some());
}

#[test]
fn retained_receiver_refuses_closed_preparation_without_losing_inputs() {
    let (project, bank, token) = fixture(false, false, 1);
    let track = project.tracks()[0].id();
    let mut editor = hex_project::Editor::new(project, 8).unwrap();
    editor
        .execute(hex_project::Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track,
                state: hex_project::default_instrument_state().unwrap(),
            },
        ))
        .unwrap();
    let mut snapshot = editor.project().snapshot();
    snapshot.retained_source_paths.push(track.value());
    let project = hex_project::Project::from_snapshot(snapshot).unwrap();
    let pointer = bank.sources.as_ptr();
    let mut custody = AudioPreparationCustody::try_new_on_control().unwrap();
    let refusal = match begin(&mut custody, &project, bank) {
        Ok(_) => panic!("retained path must refuse"),
        Err(refusal) => refusal,
    };
    assert_eq!(refusal.reason, AudioStorageError::UnsupportedGraph);
    assert_eq!(refusal.inputs.sources.as_ptr(), pointer);
    assert!(refusal.inputs.source_view(&token).is_ok());
}
#[test]
fn actual_arrangement_clips_preserve_source_handles_geometry_fades_phases_and_metadata_capacity() {
    if !super::session_source_tests::supported("arrangement_final_clips") {
        return;
    }
    for streamed in [false, true] {
        for nonneutral in [false, true] {
            let (p, b, old) = fixture(streamed, nonneutral, 2);
            let ptr = b.sources.as_ptr();
            let cap = b.sources.capacity();
            let mut c = AudioPreparationCustody::try_new_on_control().unwrap();
            let t = begin(&mut c, &p, b).ok().unwrap();
            assert_eq!(
                c.phase(),
                AudioPreparationPhase::ArrangementAndSessionSources
            );
            assert_eq!(c.installed_source_bindings(), 2);
            assert!(c.arrangement_clips.validate(c.bank.as_ref().unwrap()));
            assert_eq!(c.arrangement_clips.handles()[0], Some(c.slots[0].handle));
            assert_ne!(
                c.arrangement_clips.handles()[0],
                c.arrangement_clips.handles()[1]
            );
            for (clip, original) in c.arrangement_clips.clips().zip(p.tracks()[0].clips()) {
                assert_eq!(
                    (
                        clip.start,
                        clip.end,
                        clip.source_offset,
                        clip.source_length,
                        clip.looping
                    ),
                    (
                        original.start(),
                        original.start() + original.duration(),
                        original.source_offset() as usize,
                        original.source_length() as usize,
                        original.looping()
                    )
                );
                assert_eq!(
                    clip.metadata.as_ref().map_or(0, |m| m.source_phase),
                    original.source_phase()
                );
                assert_eq!(clip.metadata.is_some(), streamed || nonneutral);
                if !streamed {
                    let a = match &c.bank.as_ref().unwrap().sources[0].1.kind {
                        SourceKind::Resident(a) => a.clone(),
                        _ => panic!("resident"),
                    };
                    let legacy = crate::Clip::region_with_fade(
                        a,
                        original.start(),
                        original.duration(),
                        original.source_offset(),
                        original.source_length(),
                        original.looping(),
                        original.fade(),
                    )
                    .unwrap()
                    .with_source_phase(original.source_phase())
                    .unwrap();
                    for position in 0..24 {
                        assert_eq!(
                            clip.at(position, original.source_phase()),
                            legacy.at(position, original.source_phase())
                        );
                    }
                    assert_eq!(
                        clip.metadata.as_ref().and_then(|m| m.fade),
                        legacy.metadata.as_ref().and_then(|m| m.fade)
                    );
                }
            }
            let report = c.capacity_report();
            assert_eq!(
                report.arrangement_clips,
                c.arrangement_clips.capacity(true).unwrap()
            );
            assert_eq!(
                report.arrangement_clips.metadata_pointee_bytes,
                if streamed || nonneutral {
                    2 * mem::size_of::<crate::ClipMetadata>()
                } else {
                    0
                }
            );
            assert!(c.session_inventory_metadata().is_some());
            assert!(c.cancel(&t));
            c.cleanup_on_control();
            let b = c.recover_on_control(&t).unwrap();
            assert_eq!(b.sources.as_ptr(), ptr);
            assert_eq!(b.sources.capacity(), cap);
            assert!(b.source_view(&old).is_ok());
        }
    }
    eprintln!(
        "hex preparation evidence: arrangement_final_clips; supported-controls=completed; resident-streamed-neutral-phase-fade=4"
    );
}
#[test]
fn whole_batch_pair_mismatch_refuses_before_source_moves_and_recovers_exact_bank() {
    if !super::session_source_tests::supported("arrangement_final_refusal") {
        return;
    }
    let (p, b, old) = fixture(true, true, 2);
    let ptr = b.sources.as_ptr();
    let mut c = AudioPreparationCustody::try_new_on_control().unwrap();
    c.arrangement_clips.mismatch = true;
    let t = begin(&mut c, &p, b).ok().unwrap();
    assert_eq!(c.phase(), AudioPreparationPhase::Cleaning);
    assert_eq!(c.reason(), Some(AudioStorageError::SourceMismatch));
    assert_eq!(c.arrangement_clips.installed(), 0);
    assert!(
        c.slots
            .iter()
            .all(|s| s.owner.is_some() && s.disposal == Disposal::Unstarted)
    );
    assert!(c.session_inventory_metadata().is_none());
    c.cleanup_on_control();
    let b = c.recover_on_control(&t).unwrap();
    assert_eq!(b.sources.as_ptr(), ptr);
    assert!(b.source_view(&old).is_ok());
    eprintln!(
        "hex preparation evidence: arrangement_final_refusal; supported-controls=completed; originals=retained"
    );
}
#[test]
fn every_partial_move_failure_and_construction_panic_retains_persistent_custody() {
    if !super::session_source_tests::supported("arrangement_final_move_failures") {
        return;
    }
    for phase in 0..2 {
        let (p, b, old) = fixture(true, true, 2);
        let ptr = b.sources.as_ptr();
        let mut c = AudioPreparationCustody::try_new_on_control().unwrap();
        c.arrangement_clips.fail_after = Some(phase);
        let t = begin(&mut c, &p, b).ok().unwrap();
        assert_eq!(c.phase(), AudioPreparationPhase::Cleaning);
        assert_eq!(c.arrangement_clips.installed(), phase + 1);
        c.cleanup_on_control();
        let b = c.recover_on_control(&t).unwrap();
        assert_eq!(b.sources.as_ptr(), ptr);
        assert!(b.source_view(&old).is_ok());
        c.arrangement_clips.fail_after = None;
        let t = begin(&mut c, &p, b).ok().unwrap();
        assert_eq!(c.arrangement_clips.installed(), 2);
        assert!(c.cancel(&t));
        c.cleanup_on_control();
        assert!(c.recover_on_control(&t).is_some());
        let (p, b, _) = fixture(true, true, 2);
        let mut c = AudioPreparationCustody::try_new_on_control().unwrap();
        c.arrangement_clips.panic_after = Some(phase);
        let t = begin(&mut c, &p, b).ok().unwrap();
        assert_eq!(c.phase(), AudioPreparationPhase::FailedIncomplete);
        assert!(c.first_panic.is_some());
        let installed = c.arrangement_clips.installed();
        c.cleanup_on_control();
        assert_eq!(c.arrangement_clips.installed(), installed);
        assert!(c.recover_on_control(&t).is_none());
    }
    eprintln!(
        "hex preparation evidence: arrangement_final_move_failures; supported-controls=completed; failures=2; panics=2"
    );
}
#[test]
fn actual_source_destructor_probe_keeps_metadata_remaining_pairs_bank_and_first_payload_no_retry() {
    if !super::session_source_tests::supported("arrangement_final_disposal_panic") {
        return;
    }
    let (p, b, _) = fixture(true, true, 2);
    let ptr = b.sources.as_ptr();
    let mut c = AudioPreparationCustody::try_new_on_control().unwrap();
    let t = begin(&mut c, &p, b).ok().unwrap();
    let n = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&n);
    let id = std::thread::current().id();
    c.arrangement_clips.probe = Some(DropProbe(Some(Box::new(move || {
        assert_eq!(std::thread::current().id(), id);
        observed.fetch_add(1, Ordering::Relaxed);
        panic!("actual paired Arrangement source destructor probe");
    }))));
    assert!(c.cancel(&t));
    c.cleanup_on_control();
    assert_eq!(c.phase(), AudioPreparationPhase::FailedIncomplete);
    assert!(c.arrangement_clips.pending_metadata_present());
    assert!(c.arrangement_clips.pending_stream_empty());
    assert_eq!(c.arrangement_clips.installed(), 1);
    assert!(c.first_panic.is_some());
    assert_eq!(c.bank.as_ref().unwrap().sources.as_ptr(), ptr);
    c.cleanup_on_control();
    assert!(c.recover_on_control(&t).is_none());
    assert_eq!(n.load(Ordering::Relaxed), 1);
    eprintln!(
        "hex preparation evidence: arrangement_final_disposal_panic; supported-controls=completed; destructor-count=1"
    );
}
#[test]
fn actual_pair_and_box_spares_growth_peak_refusal_and_clone_conservation() {
    if !super::session_source_tests::supported("arrangement_final_capacity") {
        return;
    }
    let (p, b, old) = fixture(true, true, 2);
    let mut c = AudioPreparationCustody::try_new_on_control().unwrap();
    crate::owned_shared::reset_clone_count();
    let t = begin(&mut c, &p, b).ok().unwrap();
    let clones = crate::owned_shared::clone_count();
    assert!(clones > 0);
    let first = c.capacity_report();
    assert!(first.arrangement_clips.bytes().unwrap() > 0);
    assert!(c.cancel(&t));
    c.cleanup_on_control();
    let b = c.recover_on_control(&t).unwrap();
    let t = begin(&mut c, &p, b).ok().unwrap();
    assert_eq!(
        c.capacity_report()
            .arrangement_clips
            .previous_growth_backing_bytes,
        0
    );
    assert!(c.cancel(&t));
    c.cleanup_on_control();
    let b = c.recover_on_control(&t).unwrap();
    assert!(b.source_view(&old).is_ok());
    let t = c.begin_arrangement_on_control(&p, 11, b).ok().unwrap();
    assert_eq!(
        c.capacity_report().arrangement_clips.metadata_pointee_bytes,
        0
    );
    assert_eq!(
        c.capacity_report().arrangement_clips.pair_backing_bytes,
        first.arrangement_clips.pair_backing_bytes
    );
    assert!(c.cancel(&t));
    c.cleanup_on_control();
    let _b = c.recover_on_control(&t).unwrap();
    let (grown, b, _) = fixture(true, true, 4);
    let t = begin(&mut c, &grown, b).ok().unwrap();
    let report = c.capacity_report();
    assert!(report.arrangement_clips.previous_growth_backing_bytes > 0);
    assert_eq!(
        report.construction_peak_bytes,
        report.retained_stage_bytes
            + report.previous_slot_backing_bytes
            + report.session.previous_backing_bytes
            + report.structure.previous_growth_backing_bytes
            + report.tempo.previous_growth_backing_bytes
            + report.assembly.previous_growth_backing_bytes
            + report.arrangement_clips.previous_growth_backing_bytes
    );
    assert!(c.cancel(&t));
    c.cleanup_on_control();
    assert!(c.recover_on_control(&t).is_some());
    let (p, mut b, token) = fixture(true, true, 2);
    let ptr = b.sources.as_ptr();
    let cap = b.sources.capacity();
    b.reservation.max_prepared_data_bytes = first.retained_stage_bytes - 1;
    let mut fresh = AudioPreparationCustody::try_new_on_control().unwrap();
    let refusal = begin(&mut fresh, &p, b).err().unwrap();
    assert_eq!(refusal.reason, AudioStorageError::ReservationExceeded);
    assert_eq!(refusal.inputs.sources.as_ptr(), ptr);
    assert_eq!(refusal.inputs.sources.capacity(), cap);
    assert!(refusal.inputs.source_view(&token).is_ok());
    assert!(refusal.capacity.arrangement_clips.metadata_pointee_bytes > 0);
    let (p, b, _) = fixture(true, true, 2);
    let mut other = AudioPreparationCustody::try_new_on_control().unwrap();
    crate::owned_shared::reset_clone_count();
    let t = other
        .begin_input_on_control(AudioArrangementInput::new(&p, 11, b).with_session_inventory())
        .ok()
        .unwrap();
    assert_eq!(crate::owned_shared::clone_count(), clones);
    assert!(other.cancel(&t));
    other.cleanup_on_control();
    assert!(other.recover_on_control(&t).is_some());
    assert_eq!(
        ArrangementClipCapacity {
            pair_backing_bytes: usize::MAX,
            metadata_pointee_bytes: 1,
            ..Default::default()
        }
        .bytes(),
        Err(AudioStorageError::Overflow)
    );
    eprintln!(
        "hex preparation evidence: arrangement_final_capacity; supported-controls=completed; staging-clones={clones}"
    );
}

#[test]
fn occupied_custodian_returns_new_original_bank_without_touching_existing_final_clips() {
    if !super::session_source_tests::supported("arrangement_final_busy") {
        return;
    }
    let (p, b, _) = fixture(true, true, 2);
    let mut c = AudioPreparationCustody::try_new_on_control().unwrap();
    let live = begin(&mut c, &p, b).ok().unwrap();
    let handles = c.arrangement_clips.handles();
    let capacity = c.arrangement_clips.capacity(false).unwrap();
    let (other, b, token) = fixture(true, true, 2);
    let pointer = b.sources.as_ptr();
    let source_capacity = b.sources.capacity();
    let reservation = b.reservation;
    let refusal = begin(&mut c, &other, b).err().unwrap();
    assert_eq!(refusal.reason, AudioStorageError::Capacity);
    assert_eq!(refusal.inputs.sources.as_ptr(), pointer);
    assert_eq!(refusal.inputs.sources.capacity(), source_capacity);
    assert_eq!(refusal.inputs.reservation, reservation);
    assert!(refusal.inputs.source_view(&token).is_ok());
    assert!(c.matches(&live));
    assert_eq!(c.arrangement_clips.handles(), handles);
    assert_eq!(c.arrangement_clips.capacity(false).unwrap(), capacity);
    assert!(c.arrangement_clips.validate(c.bank.as_ref().unwrap()));
    assert!(c.cancel(&live));
    c.cleanup_on_control();
    assert!(c.recover_on_control(&live).is_some());
    eprintln!(
        "hex preparation evidence: arrangement_final_busy; supported-controls=completed; originals=retained"
    );
}
#[test]
fn equal_pcm_values_in_distinct_actual_allocations_are_not_content_deduplicated() {
    if !super::session_source_tests::supported("arrangement_final_distinct") {
        return;
    }
    let (p, b) = super::tests::fixture(1);
    let first = p.assets().next().unwrap().id();
    let track = p.tracks()[0].id();
    let reservation = b.reservation;
    drop(b);
    let mut editor = hex_project::Editor::new(p, 16).unwrap();
    let hex_project::Created::Asset(second) = editor
        .execute(hex_project::Command::from(
            hex_project::ClipCommand::AddAsset {
                path: "equal-data.wav".into(),
                sample_rate: 48000,
                frames: 8,
            },
        ))
        .unwrap()
    else {
        panic!("asset")
    };
    editor
        .execute(hex_project::Command::from(
            hex_project::ClipCommand::PlaceClip {
                track,
                asset: second,
                start: 8,
                duration: 8,
                source_offset: 0,
                source_length: 8,
                looping: false,
            },
        ))
        .unwrap();
    let sources = [first, second]
        .into_iter()
        .map(|id| {
            (
                id,
                OwnedAudioSource::try_resident(48000, vec![[0.25, -0.25]; 8])
                    .ok()
                    .unwrap(),
            )
        })
        .collect();
    let b = OwnedAudioInputs::try_new(sources, reservation)
        .ok()
        .unwrap();
    let mut c = AudioPreparationCustody::try_new_on_control().unwrap();
    let token = begin(&mut c, editor.project(), b).ok().unwrap();
    assert!(c.arrangement_clips.validate(c.bank.as_ref().unwrap()));
    {
        let mut clips = c.arrangement_clips.clips();
        let a = clips.next().unwrap().audio.as_ref().unwrap();
        let b = clips.next().unwrap().audio.as_ref().unwrap();
        assert!(!a.shares_pcm_with(b));
        assert_eq!(a.frames(), b.frames());
    }
    let sum = c
        .bank
        .as_ref()
        .unwrap()
        .sources
        .iter()
        .map(|(_, s)| {
            let (p, o) = crate::audio_input_storage::parts(s).unwrap();
            p + o
        })
        .sum::<usize>();
    assert_eq!(c.capacity_report().declared_source_bytes, sum);
    assert_ne!(
        c.arrangement_clips.handles()[0],
        c.arrangement_clips.handles()[1]
    );
    assert!(c.cancel(&token));
    c.cleanup_on_control();
    assert!(c.recover_on_control(&token).is_some());
    eprintln!(
        "hex preparation evidence: arrangement_final_distinct; supported-controls=completed; equal-content-allocations=2"
    );
}

#[test]
fn endpoint_only_fades_construct_resident_metadata_and_recover_exact_source_bank() {
    for (start, end) in [(1, 0), (0, 2), (1, 2)] {
        let (p, mut bank, old) = fixture(false, false, 1);
        bank.reservation.handle_obligations = 64;
        let mut snapshot = p.snapshot();
        let clip = &mut snapshot.tracks[0].audio_clips_mut().unwrap()[0];
        clip.fade = hex_project::ClipFade::new(clip.duration, 0, 0, 0)
            .unwrap()
            .with_shape(start, end, 500, -500)
            .unwrap();
        let project = hex_project::Project::from_snapshot(snapshot).unwrap();
        let original = &project.tracks()[0].clips()[0];
        let source = match &bank.sources[0].1.kind {
            SourceKind::Resident(audio) => audio.frames().to_vec(),
            _ => panic!("resident fixture"),
        };
        let ptr = bank.sources.as_ptr();
        let cap = bank.sources.capacity();
        let mut custody = AudioPreparationCustody::try_new_on_control().unwrap();
        let token = custody
            .begin_input_on_control(
                AudioArrangementInput::new(&project, 11, bank).with_audio_prepared_revision(),
            )
            .ok()
            .unwrap();
        assert_eq!(
            custody.phase(),
            AudioPreparationPhase::ArrangementAndSessionSources,
            "preparation refusal: {:?}",
            custody.reason()
        );
        let revision = custody.revision.owner_for_test().unwrap().as_ref();
        let clip = &revision.arrangement().tracks()[0].clips[0];
        assert_eq!(clip.metadata.as_ref().unwrap().fade, Some(original.fade()));
        let mut renderer = crate::Renderer::new(revision.arrangement());
        renderer.play();
        let mut actual = vec![[0.0; 2]; original.duration() as usize];
        for chunk in actual.chunks_mut(3) {
            renderer.render(chunk).unwrap();
        }
        let mut expected = source;
        expected[..start as usize].fill([0.0; 2]);
        expected[original.duration() as usize - end as usize..].fill([0.0; 2]);
        assert_eq!(actual, expected);
        renderer.seek(1);
        let mut seek = [[0.0; 2]; 5];
        renderer.render(&mut seek).unwrap();
        assert_eq!(seek, expected[1..6]);
        assert_eq!(
            custody
                .capacity_report()
                .arrangement_clips
                .metadata_pointee_bytes,
            mem::size_of::<crate::ClipMetadata>()
        );
        assert!(custody.cancel(&token));
        custody.cleanup_on_control();
        let bank = custody.recover_on_control(&token).unwrap();
        assert_eq!(bank.sources.as_ptr(), ptr);
        assert_eq!(bank.sources.capacity(), cap);
        assert!(bank.source_view(&old).is_ok());
    }
}

#[test]
fn sparse_native_arrangement_retains_only_event_pcm_and_recovers_source_bank() {
    use hex_project::{AudioEventEdit, Command, Editor, TrimEdge};
    if !super::session_source_tests::supported("sparse_native_arrangement") {
        return;
    }
    let mut prior_quote = None;
    let mut prior_retained = None;
    for destination in [
        32_000,
        hex_project::MAX_AUDIO_DOMAIN_FRAMES as i64 + 4_000_000,
    ] {
        let (project, mut bank, original) = fixture(false, false, 1);
        bank.reservation.handle_obligations = 64;
        let source_bank = bank.sources.as_ptr();
        let clip = project.tracks()[0].clips()[0].id();
        let mut editor = Editor::new(project, 8).unwrap();
        for operation in [
            AudioEventEdit::Split { at: 4 },
            AudioEventEdit::Place {
                event: 1,
                start: destination,
            },
        ] {
            editor
                .execute(Command::from(hex_project::ClipCommand::EditAudioEvents {
                    clip,
                    operation,
                }))
                .unwrap();
        }
        editor
            .execute(Command::from(hex_project::ClipCommand::TrimClipEdge {
                clip,
                edge: TrimEdge::Right,
                frame: destination as u64 + 4,
            }))
            .unwrap();
        let project = editor.project();
        let quote = transformed_audio_quote(project).unwrap();
        assert_eq!(*prior_quote.get_or_insert(quote), quote);
        assert!(quote.0 < 1_024, "only eight frames and two span entries");
        let mut custody = AudioPreparationCustody::try_new_on_control().unwrap();
        let token = custody
            .begin_input_on_control(
                AudioArrangementInput::new(project, 11, bank).with_audio_prepared_revision(),
            )
            .ok()
            .unwrap();
        assert_eq!(
            custody.phase(),
            AudioPreparationPhase::ArrangementAndSessionSources,
            "{:?}",
            custody.reason()
        );
        let revision = custody.revision.owner_for_test().unwrap().as_ref();
        let compiled = &revision.arrangement().tracks()[0].clips[0];
        assert_eq!(compiled.audio.as_ref().unwrap().frames().len(), 8);
        assert!(compiled.metadata.as_ref().unwrap().sparse.is_some());
        let mut renderer = crate::Renderer::new(revision.arrangement());
        renderer.seek(destination as u64 - 2);
        renderer.play();
        let mut actual = [[0.0; 2]; 8];
        for chunk in actual.chunks_mut(3) {
            renderer.render(chunk).unwrap();
        }
        assert_eq!(
            actual,
            [
                [0.0; 2], [0.0; 2], [0.25; 2], [0.25; 2], [0.25; 2], [0.25; 2], [0.0; 2], [0.0; 2]
            ]
        );
        {
            let mut ledger = crate::AudioRootStorageLedger::try_new_on_control(
                crate::AudioStorageLedgerReservation {
                    data_rows: 1024,
                    handle_rows: 128,
                    root_rows: 8,
                    max_retained_bytes: usize::MAX,
                    max_construction_peak_bytes: usize::MAX,
                },
            )
            .unwrap();
            ledger
                .borrow_custody_on_control(&custody, crate::AudioStorageRole::Current)
                .unwrap();
            let summary = ledger.summary().unwrap();
            assert!(summary.require_known_storage().is_ok());
            assert_eq!(
                *prior_retained.get_or_insert(summary.retained_bytes),
                summary.retained_bytes
            );
        }
        assert!(custody.cancel(&token));
        custody.cleanup_on_control();
        let mut bank = custody.recover_on_control(&token).unwrap();
        assert_eq!(bank.sources.as_ptr(), source_bank);
        assert!(bank.source_view(&original).is_ok());

        bank.reservation.max_prepared_data_bytes = quote.0 - 1;
        let mut custody = AudioPreparationCustody::try_new_on_control().unwrap();
        let refusal = custody
            .begin_input_on_control(
                AudioArrangementInput::new(project, 11, bank).with_audio_prepared_revision(),
            )
            .err()
            .unwrap();
        assert_eq!(refusal.reason, AudioStorageError::ReservationExceeded);
        assert_eq!(refusal.inputs.sources.as_ptr(), source_bank);
        assert!(refusal.inputs.source_view(&original).is_ok());
    }
}

mod granular;

#[test]
fn raw_recording_loop_streams_lead_in_and_exact_wrap_without_pcm() {
    for frames in [1_000_000, 19_958_400] {
        check_raw_stream(
            frames,
            hex_project::ClipGain::UNITY,
            |clip| hex_project::ClipCommand::ResizeAudioClipView {
                clip,
                operation: hex_project::AudioViewResizeOperation::ScopeRange {
                    start: 812_700,
                    end: 831_600,
                    looping: true,
                },
            },
            &[
                (0, &[0, 1, 2, 3]),
                (831_598, &[831_598, 831_599, 812_700, 812_701]),
                (850_498, &[831_598, 831_599, 812_700, 812_701]),
            ],
        );
    }
}

#[test]
fn raw_cycle_streams_from_loop_start_without_pcm() {
    check_raw_stream(
        1_000_000,
        hex_project::ClipGain::UNITY,
        |clip| hex_project::ClipCommand::ResizeAudioClipView {
            clip,
            operation: hex_project::AudioViewResizeOperation::CycleRange {
                start: 20_000,
                end: 25_000,
                looping: true,
            },
        },
        &[
            (0, &[20_000, 20_001, 20_002, 20_003]),
            (4_998, &[24_998, 24_999, 20_000, 20_001]),
            (994_998, &[24_998, 24_999, 20_000, 20_001]),
        ],
    );
}

#[test]
fn raw_one_shot_streams_only_the_source_before_a_long_silent_tail() {
    check_raw_stream_sequence(
        8_000,
        hex_project::ClipGain::UNITY,
        |clip| {
            [
                hex_project::ClipCommand::ResizeAudioClipView {
                    clip,
                    operation: hex_project::AudioViewResizeOperation::RepeatOuterEnd {
                        project_frame: hex_project::MAX_AUDIO_DOMAIN_FRAMES + 512,
                    },
                },
                hex_project::ClipCommand::SetClipLooping {
                    clip,
                    looping: false,
                },
            ]
        },
        &[
            (0, &[0, 1, 2, 3]),
            (7_998, &[7_998, 7_999]),
            (8_000, &[]),
            (hex_project::MAX_AUDIO_DOMAIN_FRAMES, &[]),
        ],
    );
}

#[test]
fn raw_slide_streams_a_five_minute_stem_until_the_silent_tail() {
    check_raw_stream(
        13_305_600,
        hex_project::ClipGain::UNITY,
        |clip| hex_project::ClipCommand::ResizeAudioClipView {
            clip,
            operation: hex_project::AudioViewResizeOperation::Slide { ticks: 383 },
        },
        &[
            (0, &[383, 384, 385, 386]),
            (13_305_215, &[13_305_598, 13_305_599]),
            (13_305_217, &[]),
        ],
    );
}

#[test]
fn long_split_with_auto_fade_streams_both_edges_without_pcm() {
    check_raw_stream(
        19_958_400,
        hex_project::ClipGain::UNITY,
        |clip| hex_project::ClipCommand::EditAudioEvents {
            clip,
            operation: hex_project::AudioEventEdit::SplitWithAutoFade {
                start: 6_000_000,
                end: Some(6_001_000),
                milliseconds: 5,
            },
        },
        &[
            (5_999_998, &[5_999_998, 5_999_999, 6_000_000, 6_000_001]),
            (6_000_998, &[6_000_998, 6_000_999, 6_001_000, 6_001_001]),
        ],
    );
}

#[test]
fn raw_split_streams_across_the_boundary_without_pcm() {
    for gain in [
        hex_project::ClipGain::UNITY,
        hex_project::ClipGain::new(-6_000).unwrap(),
    ] {
        check_raw_stream(
            13_305_600,
            gain,
            |clip| hex_project::ClipCommand::EditAudioEvents {
                clip,
                operation: hex_project::AudioEventEdit::Split { at: 6_000_000 },
            },
            &[(5_999_998, &[5_999_998, 5_999_999, 6_000_000, 6_000_001])],
        );
    }
}

fn check_raw_stream(
    frames: u64,
    gain: hex_project::ClipGain,
    command: impl FnOnce(hex_project::ClipId) -> hex_project::ClipCommand,
    reads: &[(u64, &[u64])],
) {
    check_raw_stream_sequence(frames, gain, |clip| [command(clip)], reads);
}

fn check_raw_stream_sequence<const N: usize>(
    frames: u64,
    gain: hex_project::ClipGain,
    commands: impl FnOnce(hex_project::ClipId) -> [hex_project::ClipCommand; N],
    reads: &[(u64, &[u64])],
) {
    use hex_project::{ClipCommand, Command, Created, Editor, Project};
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Imported { clip, asset, .. } = editor
        .execute(Command::from(ClipCommand::ImportAudioTrack {
            name: "long".into(),
            path: "long.wav".into(),
            sample_rate: 48_000,
            frames,
        }))
        .unwrap()
    else {
        panic!("import")
    };
    if gain != hex_project::ClipGain::UNITY {
        editor
            .execute(Command::from(ClipCommand::EditAudioEvents {
                clip,
                operation: hex_project::AudioEventEdit::SetGain { event: 1, gain },
            }))
            .unwrap();
        editor
            .execute(Command::from(ClipCommand::SetAudioClipGain {
                clip,
                millidb: 3_000,
            }))
            .unwrap();
    }
    for command in commands(clip) {
        editor.execute(Command::from(command)).unwrap();
    }
    let project = editor.project();
    let raw = crate::StreamedSourceMetadata::new(
        crate::StreamSourceKey::new(11, asset),
        48_000,
        48_000,
        frames,
        frames,
        hex_project::IDENTITY_CONVERSION,
        [7; 32],
    )
    .unwrap();
    let sources = std::collections::BTreeMap::from([(
        asset,
        crate::compile::PreparedAudioSource::Streamed(Arc::new(raw.clone())),
    )]);
    let compiled =
        crate::compile::project_with_prepared_audio_sources(project, &sources, 11).unwrap();
    assert!(compiled.contains_streamed_sources());
    let quote = crate::AudioCandidateReservationQuote::for_project(project, 1).unwrap();
    assert_eq!(quote.prepared_pcm_frames, 0);
    let bank = OwnedAudioInputs::try_new(
        vec![(asset, OwnedAudioSource::try_streamed(raw).ok().unwrap())],
        quote.storage_reservation(4096).unwrap(),
    )
    .ok()
    .unwrap();
    let mut custody = AudioPreparationCustody::try_new_on_control().unwrap();
    let token = begin(&mut custody, project, bank).ok().unwrap();
    let prepared = custody.arrangement_clips.clips().next().unwrap();
    assert_eq!(
        prepared.metadata.as_ref().unwrap().gain,
        project.clip(clip).unwrap().gain().linear() * gain.linear()
    );
    let events = project.clip(clip).unwrap().audio_events();
    for &(at, expected) in reads {
        if events.events.iter().any(|e| e.fade.is_some()) {
            check_split_pcm(prepared, at, &events);
        }
        let mut frames = Vec::new();
        prepared.visit_streamed_spans(at, at + 4, |_, span| {
            frames.extend(span.source_frame..span.source_frame + span.count as u64);
            span.count
        });
        assert_eq!(frames, expected);
    }
    assert!(custody.cancel(&token));
    custody.cleanup_on_control();
    assert!(custody.recover_on_control(&token).is_some());
}

#[test]
fn consolidated_instances_keep_native_audio_shared_across_long_faded_sections() {
    use hex_project::{BounceAdoption, BounceTarget, ClipCommand, Command, Editor};
    if !super::session_source_tests::supported("consolidated_instances") {
        return;
    }
    let (project, mut bank, original) = fixture(false, false, 2);
    bank.reservation.handle_obligations = 64;
    let length = hex_project::MAX_ARRANGEMENT_BOUNCE_FRAMES + 8;
    let mut snapshot = project.snapshot();
    for (index, c) in snapshot.tracks[0]
        .audio_clips_mut()
        .unwrap()
        .iter_mut()
        .enumerate()
    {
        c.start = index as u64 * length;
        c.duration = length;
        c.looping = true;
        c.fade = hex_project::ClipFade::new(length, 0, index as u64 * 3, 2 - index as u64).unwrap();
    }
    let project = hex_project::Project::from_snapshot(snapshot).unwrap();
    let clips = project.tracks()[0].clips().iter().map(|c| c.id()).collect();
    let mut editor = Editor::new(project, 8).unwrap();
    editor
        .execute(Command::from(ClipCommand::CommitArrangementBounce {
            target: BounceTarget::Consolidate { clips, range: None },
            in_place: true,
            adoption: BounceAdoption::NewTracks,
            files: vec![],
        }))
        .unwrap();
    let first = editor.project().tracks()[0].clips()[0].id();
    let hex_project::Created::Clip(copy) = editor
        .execute(Command::from(ClipCommand::DuplicateClip(first)))
        .unwrap()
    else {
        panic!("copy")
    };
    editor
        .execute(Command::from(ClipCommand::CommitArrangementBounce {
            target: BounceTarget::Consolidate {
                clips: vec![first, copy],
                range: None,
            },
            in_place: true,
            adoption: BounceAdoption::NewTracks,
            files: vec![],
        }))
        .unwrap();
    let project = editor.project();
    assert_eq!(project.tracks()[0].clips().len(), 1);
    assert_eq!(transformed_audio_quote(project).unwrap().0, 0);
    let mut custody = AudioPreparationCustody::try_new_on_control().unwrap();
    let token = custody
        .begin_input_on_control(
            AudioArrangementInput::new(project, 11, bank).with_audio_prepared_revision(),
        )
        .ok()
        .unwrap();
    let revision = custody.revision.owner_for_test().unwrap().as_ref();
    let parts = &revision.arrangement().tracks()[0].clips;
    assert_eq!(parts.len(), 2);
    assert_eq!(revision.arrangement().audible_end_frame(), Some(4 * length));
    let audio = parts[0].audio.as_ref().unwrap();
    assert!(
        parts
            .iter()
            .all(|part| audio.shares_pcm_with(part.audio.as_ref().unwrap()))
    );
    let mut renderer = crate::Renderer::new(revision.arrangement());
    let sections = project.tracks()[0].clips()[0].audio_sections().unwrap();
    for join in 1..4 {
        let start = join * length - 4;
        renderer.seek(start);
        renderer.play();
        let mut actual = [[0.0; 2]; 9];
        renderer.render(&mut actual).unwrap();
        for (i, sample) in actual.iter().enumerate() {
            let t = start + i as u64;
            let root = &sections[(t / length) as usize % sections.len()].clip;
            assert_eq!(*sample, [0.25 * root.fade().gain_at(t % length); 2]);
        }
    }
    assert!(custody.cancel(&token));
    custody.cleanup_on_control();
    assert!(
        custody
            .recover_on_control(&token)
            .unwrap()
            .source_view(&original)
            .is_ok()
    );
}

fn check_split_pcm(clip: &crate::Clip, at: u64, events: &hex_project::AudioEvents) {
    struct ConstantPage(Vec<crate::Frame>);
    impl crate::MediaPages for ConstantPage {
        fn page(
            &mut self,
            _: crate::StreamSourceKey,
            page_index: u64,
        ) -> Option<crate::BorrowedMediaPage<'_>> {
            Some(crate::BorrowedMediaPage {
                page_index,
                frames: &self.0,
            })
        }
        fn request_page(&mut self, _: crate::StreamSourceKey, _: u64) {
            panic!("unexpected miss");
        }
    }
    let mut pages = ConstantPage(vec![[1.0; 2]; crate::STREAM_PAGE_FRAMES]);
    let mut out = [[0.0; 2]; 4];
    clip.visit_streamed_spans(at, at + 4, |source, span| {
        crate::streamed_span::render_streamed_page_span(
            crate::PreparedTrackMix::identity(),
            source,
            span,
            &mut out,
            &mut pages,
        )
    });
    for (i, sample) in out.iter().enumerate() {
        let frame = at + i as u64;
        let event = events
            .events
            .iter()
            .find(|e| e.start <= frame && frame < e.end)
            .unwrap();
        let fade = event.fade.unwrap();
        assert_eq!(*sample, [fade.shape().gain_at(frame - event.start); 2]);
    }
}
