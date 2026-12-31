//! Audio import, resident decoding, gain-lane, bounce and arrangement-section worker operations.
use super::super::*;
use std::ops::ControlFlow;

mod import_requests;
mod normalize;
mod processing;

/// Decode and convert `path` for a resident import, bounded by the remaining
/// resident frame budget. Callers first offer the file to
/// [`Session::unchanged_resident_import`], which needs no decode.
pub(crate) fn decode_resident_member(
    session: &Session,
    path: PathBuf,
    decode: &mut truncated_import::ImportDecode,
) -> Result<PreparedImport, String> {
    let remaining_frames = session
        .max_resident_frames()
        .saturating_sub(session.resident_frames());
    decode
        .prepare_resident(session, path, remaining_frames)
        .map_err(|error| {
            hex_storage::text::lowercase_outside_verbatim(&truncated_import::decode_error_text(
                error,
            ))
        })
}

/// Import `path` onto a new track. An unchanged file already resident reuses
/// its asset without decoding; see `import_reuse`.
pub(crate) fn import(
    session: &mut Session,
    path: PathBuf,
    previous: Option<&PreparedRevision>,
    admission: sampler_export::Admission<'_>,
    decode: &mut truncated_import::ImportDecode,
) -> Result<Arc<PreparedRevision>, String> {
    let path = absolute_document_path(&path)?;
    let reused = session.unchanged_resident_import(&path);
    if reused.is_none()
        && let Some(source) = decode
            .plan(session, &path, None)
            .map_err(|e| e.to_string())?
    {
        return session
            .import_verified_revision(
                source,
                VerifiedImportDestination::NewTrack {
                    before: None,
                    start: 0,
                },
                previous,
            )
            .map(|(_, prepared)| prepared)
            .map_err(|e| e.to_string());
    }

    let prepared = match reused {
        Some(prepared) => prepared,
        None => decode_resident_member(session, path, decode)?,
    };
    admission
        .check_legacy_stage(session, std::slice::from_ref(&prepared))
        .map_err(|e| e.to_string())?;
    session
        .import_prepared_revision(prepared, previous)
        .map(|(_, revision)| revision)
        .map_err(|error| hex_storage::text::lowercase_outside_verbatim(&error.to_string()))
}

/// Borrowed worker compilation, admission, and decode context for single-file
/// audio imports.
pub(super) struct AudioImportContext<'a> {
    pub(super) previous: Option<&'a PreparedRevision>,
    pub(super) admission: sampler_export::Admission<'a>,
    pub(super) decode: &'a mut truncated_import::ImportDecode,
    pub(super) auto_color_group_tracks: bool,
}

pub(crate) fn import_to_track(
    session: &mut Session,
    path: PathBuf,
    track: hex_project::TrackId,
    start: u64,
    overwrite: bool,
    import_ctx: AudioImportContext<'_>,
) -> Result<Arc<PreparedRevision>, String> {
    let AudioImportContext {
        previous,
        admission,
        decode,
        auto_color_group_tracks: _,
    } = import_ctx;
    let path = absolute_document_path(&path)?;
    let reused = session.unchanged_resident_import(&path);
    if reused.is_none()
        && let Some(source) = decode
            .plan(session, &path, None)
            .map_err(|e| e.to_string())?
    {
        return session
            .import_verified_revision(
                source,
                VerifiedImportDestination::Track {
                    track,
                    start,
                    overwrite,
                },
                previous,
            )
            .map(|(_, prepared)| prepared)
            .map_err(|e| e.to_string());
    }

    let prepared = match reused {
        Some(prepared) => prepared,
        None => decode_resident_member(session, path, decode)?,
    };
    admission
        .check_legacy_stage(session, std::slice::from_ref(&prepared))
        .map_err(|e| e.to_string())?;
    let imported = if overwrite {
        session.import_prepared_audio_clip_with_overwrite_revision(prepared, track, start, previous)
    } else {
        session.import_prepared_audio_clip_revision(prepared, track, start, previous)
    };
    imported
        .map(|(_, revision)| revision)
        .map_err(|error| hex_storage::text::lowercase_outside_verbatim(&error.to_string()))
}

pub(crate) fn import_to_new_track(
    session: &mut Session,
    path: PathBuf,
    before_track: Option<hex_project::TrackId>,
    start: u64,
    import_ctx: AudioImportContext<'_>,
) -> Result<Arc<PreparedRevision>, String> {
    let AudioImportContext {
        previous,
        admission,
        decode,
        auto_color_group_tracks,
    } = import_ctx;
    let path = absolute_document_path(&path)?;
    let reused = session.unchanged_resident_import(&path);
    if reused.is_none()
        && let Some(source) = decode
            .plan(session, &path, None)
            .map_err(|e| e.to_string())?
    {
        return session
            .import_verified_revision_with_auto_group_color(
                source,
                VerifiedImportDestination::NewTrack {
                    before: before_track,
                    start,
                },
                previous,
                auto_color_group_tracks,
            )
            .map(|(_, prepared)| prepared)
            .map_err(|e| e.to_string());
    }

    let project = session.project();
    if project.tracks().len() >= hex_project::MAX_TRACKS {
        return Err("track limit reached".into());
    }
    if before_track.is_some_and(|track| project.track(track).is_none()) {
        return Err("track insertion anchor no longer exists".into());
    }
    if reused.is_none() && project.assets().count() >= hex_project::MAX_ASSETS {
        return Err("asset limit reached".into());
    }
    let prepared = match reused {
        Some(prepared) => prepared,
        None => decode_resident_member(session, path, decode)?,
    };
    admission
        .check_legacy_stage(session, std::slice::from_ref(&prepared))
        .map_err(|e| e.to_string())?;
    session
        .import_prepared_audio_track_at_revision_with_auto_group_color(
            prepared,
            before_track,
            start,
            previous,
            auto_color_group_tracks,
        )
        .map(|(_, revision)| revision)
        .map_err(|error| hex_storage::text::lowercase_outside_verbatim(&error.to_string()))
}

pub(crate) fn import_to_new_track_with_gain(
    session: &mut Session,
    path: PathBuf,
    before_track: Option<hex_project::TrackId>,
    start: u64,
    gain: f32,
    import_ctx: AudioImportContext<'_>,
) -> Result<Arc<PreparedRevision>, String> {
    let AudioImportContext {
        previous,
        admission,
        decode,
        auto_color_group_tracks,
    } = import_ctx;
    let options = crate::import_batch::AudioImportOptions {
        new_track_gain: Some(gain),
        overwrite: false,
        auto_color_group_tracks,
        ..Default::default()
    };
    options.validate().map_err(|error| error.to_string())?;
    let path = absolute_document_path(&path)?;
    let destination = AudioBatchDestination::NewTracks {
        before_track,
        start,
    };
    let reused = session.unchanged_resident_import(&path);
    if reused.is_none()
        && let Some(source) = decode
            .plan(session, &path, None)
            .map_err(|e| e.to_string())?
    {
        let expected = session.project_arc();
        return session
            .import_verified_batch_with(
                crate::verified_import::VerifiedBatchImport {
                    recording: None,
                    sources: vec![source],
                    destination,
                    expected: &expected,
                    previous,
                    options,
                },
                || Ok(()),
                crate::import_batch::prepare_asset_free,
            )
            .map(|(_, prepared)| prepared)
            .map_err(|e| e.to_string());
    }
    let prepared = match reused {
        Some(prepared) => prepared,
        None => decode_resident_member(session, path, decode)?,
    };
    admission
        .check_legacy_stage(session, std::slice::from_ref(&prepared))
        .map_err(|e| e.to_string())?;
    let expected = session.project_arc();
    session
        .import_prepared_batch_with(
            crate::import_batch::PreparedBatchImport {
                recording: None,
                prepared: vec![prepared],
                destination,
                expected_project: &expected,
                previous,
                options,
            },
            || Ok(()),
            crate::import_batch::prepare_asset_free,
        )
        .map(|(_, prepared)| prepared)
        .map_err(|e| hex_storage::text::lowercase_outside_verbatim(&e.to_string()))
}

pub(crate) fn import_to_session(
    session: &mut Session,
    path: PathBuf,
    track: hex_project::TrackId,
    scene: hex_project::SceneId,
    previous: Option<&PreparedRevision>,
    admission: sampler_export::Admission<'_>,
    decode: &mut truncated_import::ImportDecode,
) -> Result<Arc<PreparedRevision>, String> {
    let path = absolute_document_path(&path)?;
    let reused = session.unchanged_resident_import(&path);
    if reused.is_none()
        && let Some(source) = decode
            .plan(session, &path, None)
            .map_err(|e| e.to_string())?
    {
        return session
            .import_verified_revision(
                source,
                VerifiedImportDestination::Session {
                    track,
                    scene,
                    repeat: hex_project::SessionAudioRepeat::Once,
                },
                previous,
            )
            .map(|(_, prepared)| prepared)
            .map_err(|e| e.to_string());
    }

    let prepared = match reused {
        Some(prepared) => prepared,
        None => decode_resident_member(session, path, decode)?,
    };
    admission
        .check_legacy_stage(session, std::slice::from_ref(&prepared))
        .map_err(|e| e.to_string())?;
    session
        .import_session_audio_clip_revision(prepared, track, scene, previous)
        .map(|(_, revision)| revision)
        .map_err(|error| hex_storage::text::lowercase_outside_verbatim(&error.to_string()))
}

pub(super) fn handle(ctx: &mut WorkerDispatch<'_>, request: Request) -> ControlFlow<()> {
    match request {
        Request::NormalizeAudio {
            project_generation,
            revision,
            targets,
        } => {
            if let Err(reason) = normalize::normalize(ctx, project_generation, revision, &targets) {
                ctx.outcome.error = Some(reason);
            }
            ControlFlow::Continue(())
        }
        Request::GroupAudioEvents { .. }
        | Request::ReplaceClipSampleFile { .. }
        | Request::InsertProjectSample { .. }
        | Request::ImportAudioBatch { .. }
        | Request::Import(_)
        | Request::ImportToTrack { .. }
        | Request::ImportToTrackWithOverwrite { .. }
        | Request::ImportToNewTrack { .. }
        | Request::ImportToNewTrackWithGain { .. }
        | Request::ImportToSession { .. } => import_requests::handle(ctx, request),
        Request::ArmGainRecording { .. }
        | Request::GainLane { .. }
        | Request::BounceArrangement { .. }
        | Request::SaveLibraryItem { .. }
        | Request::CollectBouncedSamples { .. }
        | Request::PasteBounce { .. }
        | Request::ConvertClip { .. }
        | Request::RemoveClipSilence { .. }
        | Request::EditArrangementSection { .. } => processing::handle(ctx, request),
        _ => {
            ctx.outcome.error = Some("unexpected worker dispatch route".into());
            ControlFlow::Continue(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resident_single_file_respects_the_combined_source_and_output_allowance() {
        use crate::service::service_tests::{TestDir, wav_mono};
        let files = TestDir::new();
        let path = files.0.join("kick.wav");
        std::fs::write(&path, wav_mono(&[1024; 32])).unwrap();
        let prepare = |rate, frames| {
            let session = Session::new(rate, 8, frames).unwrap();
            decode_resident_member(
                &session,
                path.clone(),
                &mut truncated_import::ImportDecode::default(),
            )
        };
        let mixed = prepare(24_000, 48).unwrap();
        assert_eq!(mixed.retained_pcm_frames().unwrap(), 48);
        assert!(
            prepare(24_000, 47).is_err(),
            "32 decoded and 16 playback frames exceed 47"
        );
        assert_eq!(
            prepare(48_000, 32).unwrap().retained_pcm_frames().unwrap(),
            32
        );
        assert!(
            matches!(prepare(48_000, 31), Err(reason) if reason.contains("remaining resident audio frames"))
        );
    }

    #[test]
    fn decode_resident_member_refuses_when_resident_budget_exhausted() {
        let session = Session::new(48_000, 8, 0).unwrap();
        let mut decode = truncated_import::ImportDecode::default();
        match decode_resident_member(&session, PathBuf::from("sample.wav"), &mut decode) {
            Err(err) => assert_eq!(err, "resident audio frame limit reached"),
            Ok(_) => panic!("expected resident frame limit refusal"),
        }
    }
}
