use super::*;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::AtomicU64,
};
static NEXT: AtomicU64 = AtomicU64::new(0);
struct Files(PathBuf);
impl Files {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "hex-batch-decode-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
    fn wav(&self, name: &str, rate: u32, frames: u32, value: i16) -> PathBuf {
        let path = self.0.join(name);
        let mut bytes = header(rate, frames);
        for _ in 0..frames {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        fs::write(&path, bytes).unwrap();
        path
    }
    fn bad(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, b"unsupported media").unwrap();
        path
    }
}
impl Drop for Files {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
fn header(rate: u32, frames: u32) -> Vec<u8> {
    let bytes = frames * 2;
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + bytes).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16_u32.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&rate.to_le_bytes());
    wav.extend_from_slice(&(rate * 2).to_le_bytes());
    wav.extend_from_slice(&2_u16.to_le_bytes());
    wav.extend_from_slice(&16_u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&bytes.to_le_bytes());
    wav
}
fn context() -> AudioBatchContext {
    AudioBatchContext {
        project_generation: 7,
        revision: 19,
        active_gesture: false,
    }
}
fn session() -> Session {
    Session::new(48_000, 16, 8_000_000).unwrap()
}
fn destination() -> AudioBatchDestination {
    AudioBatchDestination::NewTracks {
        before_track: None,
        start: 8,
    }
}
fn capture(s: &Session, paths: Vec<PathBuf>) -> AudioBatchImport {
    AudioBatchImport::capture(paths, destination(), s, context()).unwrap()
}
/// A valid mono PCM WAV with optional sparse JUNK after its audio data.
fn sparse_batch_member(path: &Path, frames: u32, file_bytes: u32) {
    use std::io::{Seek, SeekFrom, Write};
    let mut wav = header(48_000, frames);
    wav[4..8].copy_from_slice(&(file_bytes - 8).to_le_bytes());
    let mut file = fs::File::create(path).unwrap();
    file.write_all(&wav).unwrap();
    let audio_end = 44 + 2 * frames;
    if file_bytes > audio_end {
        file.seek(SeekFrom::Start(u64::from(audio_end))).unwrap();
        file.write_all(b"JUNK").unwrap();
        file.write_all(&(file_bytes - audio_end - 8).to_le_bytes())
            .unwrap();
    }
    file.set_len(u64::from(file_bytes)).unwrap();
}

#[test]
fn ordinary_batch_selects_file_backing_at_either_per_file_limit() {
    use crate::{
        DocumentAudioMode, SourcePlanReservation,
        resident_import::{IMPORT_FILE_LIMIT, IMPORT_FRAME_LIMIT},
    };
    let files = Files::new();
    let path = files.0.join("large.wav");
    let bytes = u32::try_from(IMPORT_FILE_LIMIT).unwrap();
    let frames = u32::try_from(IMPORT_FRAME_LIMIT).unwrap();
    let reservation = SourcePlanReservation {
        reader: hex_media::VerifiedWavReaderLimits::new(
            hex_media::WavReaderLimits::new(u64::from(bytes) + 2, u64::from(frames) + 1, 32, 4096),
            1024 * 1024,
        ),
        max_retained_sources: 4,
        max_path_bytes: 4096,
        max_manifest_bytes: 1024 * 1024,
    };
    let session = || {
        Session::new_with_audio_mode(
            48_000,
            16,
            16_000_000,
            DocumentAudioMode::Resident,
            Some(reservation),
        )
        .unwrap()
    };
    let s = session();
    for (count, len, needs_file) in [
        (frames, 44 + 2 * frames, false),
        (frames + 1, 46 + 2 * frames, true),
        (8, bytes, false),
        (8, bytes + 2, true),
    ] {
        sparse_batch_member(&path, count, len);
        let job = capture(&s, vec![path.clone()]);
        assert_eq!(
            job.requires_file_backing(Some(reservation), &mut context)
                .unwrap(),
            needs_file,
            "{count} frames, {len} bytes"
        );
    }
    // The final source has eight audio frames and crosses only the encoded byte cap.
    for background in [false, true] {
        let mut s = session();
        let mut job = capture(&s, vec![path.clone()]);
        if background {
            let request = BackgroundAudioRead::new(job, &s).unwrap().read();
            let crate::service::Request::ImportAudioBatch {
                work: AudioBatchWork::Install(prepared),
                paths,
                destination,
                context,
                control,
                options,
                ..
            } = request
            else {
                panic!("expected prepared batch install")
            };
            job = AudioBatchImport::capture_with_control(
                paths,
                destination,
                &s,
                context,
                control,
                options,
            )
            .unwrap();
            prepared.attach(&mut job, &s).unwrap();
        }
        let (_, graph) = job.run(&mut s, None, context).unwrap();
        assert!(graph.arrangement().contains_streamed_sources());
        assert_eq!(s.resident_frames(), 0);
        let clip = &s.project().tracks()[0].clips()[0];
        assert_eq!((clip.start(), clip.duration()), (8, 8));
    }
}

fn unchanged(s: &Session, before: &Project, bank: usize, frames: u64) {
    assert_eq!(s.project(), before);
    assert_eq!(s.media.len(), bank);
    assert_eq!(s.resident_frames(), frames);
}
fn asset(result: Created) -> hex_project::AssetId {
    match result {
        Created::Imported { asset, .. } => asset,
        _ => panic!(),
    }
}

#[test]
fn real_ordered_mixed_rate_import_progress_paths_and_undo_redo_without_reopen() {
    let files = Files::new();
    let first = files.wav("z-MiXeD.WAV", 24_000, 5, 8192);
    let last = files.wav("A.wav", 48_000, 7, -8192);
    let input = vec![first.clone(), last.clone()];
    let originals: Vec<_> = input.iter().map(|p| fs::read(p).unwrap()).collect();
    let mut s = session();
    let op = capture(&s, input.clone());
    let control = op.control();
    assert_eq!(control.progress().phase, AudioBatchPhase::Queued);
    assert_eq!(control.progress().total_members, 2);
    let mut phases = Vec::new();
    let (created, _) = op
        .run(&mut s, None, || {
            phases.push(control.progress());
            context()
        })
        .unwrap();
    assert!(phases.iter().any(|p| p.phase == AudioBatchPhase::Decoding
        && p.member == 1
        && p.completed_members == 0));
    assert!(phases.iter().any(|p| p.phase == AudioBatchPhase::Converting
        && p.member == 2
        && p.completed_members == 1));
    assert!(
        phases
            .iter()
            .any(|p| p.phase == AudioBatchPhase::Prepared && p.completed_members == 2)
    );
    assert!(phases.iter().any(|p| p.phase == AudioBatchPhase::Compiling));
    let progress = control.progress();
    assert_eq!(progress.phase, AudioBatchPhase::Completed);
    assert_eq!(progress.completed_members, 2);
    assert_eq!(control.request_cancel(), AudioBatchCancel::TooLate);
    assert_eq!(s.resident_frames(), 22);
    for (i, result) in created.iter().enumerate() {
        let id = asset(*result);
        let metadata = s.project().assets().find(|a| a.id() == id).unwrap();
        assert_eq!(metadata.path(), input[i]);
        assert_eq!(fs::read(&input[i]).unwrap(), originals[i]);
        assert_eq!(
            s.audio(id).unwrap().frames().len(),
            if i == 0 { 10 } else { 7 }
        );
        assert_eq!(
            s.audio(id).unwrap().frames()[2][0].is_sign_positive(),
            i == 0
        );
        fs::remove_file(&input[i]).unwrap();
    }
    let after = s.project().clone();
    assert!(s.undo());
    assert!(s.project().tracks().is_empty());
    assert!(!s.editor.can_undo());
    assert!(s.redo());
    assert_eq!(s.project(), &after);
}

#[test]
fn one_file_with_legacy_riff_size_matches_worker_decode_and_single_import() {
    let files = Files::new();
    let path = files.wav("Source.wav", 24_000, 6, 1234);
    let mut original = fs::read(&path).unwrap();
    // Complete PCM chunks with the observed legacy four-byte container overrun.
    let legacy_size = u32::try_from(original.len() - 4).unwrap();
    original[4..8].copy_from_slice(&legacy_size.to_le_bytes());
    fs::write(&path, &original).unwrap();
    // Both import routes start from the same authored project. Cyan is the
    // only unused hue, so creation remains deterministic without replacing
    // production randomness or discarding colors from the comparison.
    let mut fixture = hex_project::Editor::new(Project::new(48_000).unwrap(), 32).unwrap();
    for color in hex_project::ElementColor::TRACK_CHOICES
        .into_iter()
        .filter(|color| *color != hex_project::ElementColor::Cyan)
    {
        let Created::Track(track) = fixture
            .execute(hex_project::Command::from(
                hex_project::TrackCommand::AddTrack {
                    name: "authored color fixture".into(),
                },
            ))
            .unwrap()
        else {
            panic!("expected track")
        };
        fixture
            .execute(hex_project::Command::from(
                hex_project::TrackCommand::SetTrackColor { track, color },
            ))
            .unwrap();
    }
    let baseline = fixture.project().clone();
    let mut old = Session::from_loaded(baseline.clone(), 16, 8_000_000, Vec::new()).unwrap();
    let mut new = Session::from_loaded(baseline, 16, 8_000_000, Vec::new()).unwrap();
    let decoded = crate::resident_import::decode_resident_import(&path).unwrap();
    let prepared = PreparedImport::at_rate(
        decoded,
        48_000,
        ResampleLimits {
            max_source_frames: SOURCE_FRAMES,
            max_output_frames: 8_000_000,
        },
    )
    .unwrap();
    old.import_prepared_audio_track_at_revision(prepared, None, 8, None)
        .unwrap();
    capture(&new, vec![path.clone()])
        .run(&mut new, None, context)
        .unwrap();
    assert_eq!(fs::read(&path).unwrap(), original);
    assert_eq!(
        old.project().tracks().last().unwrap().color(),
        hex_project::ElementColor::Cyan
    );
    assert_eq!(old.project(), new.project());
    assert_eq!(old.resident_frames(), new.resident_frames());
    assert_eq!(old.resident_waveform_bytes(), new.resident_waveform_bytes());
    let after = old.project().clone();
    assert!(old.undo() && new.undo());
    assert_eq!(
        old.project(),
        new.project(),
        "complete canonical undo states"
    );
    assert!(old.redo() && new.redo());
    assert_eq!(old.project(), &after);
    assert_eq!(new.project(), &after);
}

#[test]
fn unsupported_middle_and_end_and_missing_paths_refuse_whole_batch() {
    let files = Files::new();
    let good = files.wav("good.wav", 48_000, 3, 1);
    let bad = files.bad("bad.wav");
    for index in [1, 2] {
        let mut s = session();
        let before = s.project().clone();
        let mut paths = vec![good.clone(); 3];
        paths[index] = bad.clone();
        let op = capture(&s, paths);
        let control = op.control();
        let error = op.run(&mut s, None, context).unwrap_err();
        assert!(matches!(error,AudioBatchError::Member {member,..} if member==index+1));
        assert!(error.to_string().contains("audio batch refused at file"));
        unchanged(&s, &before, 0, 0);
        assert!(!s.editor.can_undo());
        assert_eq!(control.progress().phase, AudioBatchPhase::Failed);
        assert_eq!(control.progress().completed_members, index);
        assert_eq!(control.request_cancel(), AudioBatchCancel::Finished);
    }
    let mut s = session();
    let before = s.project().clone();
    assert!(matches!(
        capture(&s, vec![files.0.join("missing.wav")]).run(&mut s, None, context),
        Err(AudioBatchError::Member { .. })
    ));
    unchanged(&s, &before, 0, 0);
}

#[test]
fn cancellation_before_io_between_members_and_after_compile_never_commits() {
    let files = Files::new();
    let good = files.wav("good.wav", 48_000, 3, 1);
    for moment in [0, 1, 2] {
        let mut s = session();
        let before = s.project().clone();
        let op = capture(&s, vec![good.clone(), good.clone()]);
        let control = op.control();
        if moment == 0 {
            assert_eq!(control.request_cancel(), AudioBatchCancel::Requested);
        }
        let mut compiling_checks = 0;
        let result = op.run(&mut s, None, || {
            let p = control.progress();
            if p.phase == AudioBatchPhase::Compiling {
                compiling_checks += 1;
            }
            if (moment == 1 && p.phase == AudioBatchPhase::Prepared && p.completed_members == 1)
                || (moment == 2 && compiling_checks == 2)
            {
                assert_eq!(control.request_cancel(), AudioBatchCancel::Requested);
            }
            context()
        });
        assert!(matches!(result, Err(AudioBatchError::Canceled)));
        unchanged(&s, &before, 0, 0);
        assert!(!s.editor.can_undo());
        assert_eq!(control.progress().phase, AudioBatchPhase::Canceled);
        if moment == 2 {
            assert_eq!(compiling_checks, 2);
        }
    }
}

#[test]
fn generation_revision_gesture_and_actual_project_changes_refuse() {
    let files = Files::new();
    let good = files.wav("good.wav", 48_000, 3, 1);
    for changed in [
        AudioBatchContext {
            revision: 20,
            ..context()
        },
        AudioBatchContext {
            project_generation: 8,
            ..context()
        },
        AudioBatchContext {
            active_gesture: true,
            ..context()
        },
    ] {
        let mut s = session();
        let before = s.project().clone();
        let op = capture(&s, vec![good.clone()]);
        let control = op.control();
        let mut compiling_checks = 0;
        let result = op.run(&mut s, None, || {
            if control.progress().phase == AudioBatchPhase::Compiling {
                compiling_checks += 1;
            }
            if compiling_checks == 2 {
                changed
            } else {
                context()
            }
        });
        assert!(matches!(result, Err(AudioBatchError::ContextChanged)));
        unchanged(&s, &before, 0, 0);
        assert_eq!(compiling_checks, 2);
    }
    let mut s = session();
    let op = capture(&s, vec![good]);
    s.editor
        .execute(hex_project::Command::from(
            hex_project::TrackCommand::MasterGain { gain: 0.5 },
        ))
        .unwrap();
    let before = s.project().clone();
    assert!(matches!(
        op.run(&mut s, None, context),
        Err(AudioBatchError::ContextChanged)
    ));
    unchanged(&s, &before, 0, 0);
}

#[test]
fn aggregate_budget_counts_retained_undo_media_and_converted_lengths() {
    let files = Files::new();
    let ten = files.wav("ten.wav", 48_000, 10, 1);
    let six = files.wav("six.wav", 24_000, 3, 2);
    let mut s = Session::new(48_000, 16, 20).unwrap();
    capture(&s, vec![ten]).run(&mut s, None, context).unwrap();
    assert!(s.undo());
    let before = s.project().clone();
    let op = capture(&s, vec![six.clone(), six]);
    let control = op.control();
    assert!(matches!(
        op.run(&mut s, None, context),
        Err(AudioBatchError::Member { member: 2, .. })
    ));
    unchanged(&s, &before, 1, 10);
    assert!(s.editor.can_redo());
    assert!(!s.editor.can_undo());
    assert_eq!(control.progress().completed_members, 1);
    assert!(s.redo());
}

#[test]
fn mixed_rate_import_charges_source_before_converting_and_accepts_exact_fits() {
    let files = Files::new();
    let mixed = files.wav("mixed.wav", 24_000, 32, 8192);
    let same = files.wav("same.wav", 48_000, 32, 8192);
    let mut s = session();
    let before = s.project().clone();
    let op = capture(&s, vec![mixed.clone()]).with_pcm_frame_allowance(95);
    let control = op.control();
    let mut converted = 0;
    let refused = op.run(&mut s, None, || {
        let progress = control.progress();
        if progress.phase == AudioBatchPhase::Converting {
            converted = converted.max(progress.member_progress);
        }
        context()
    });
    assert!(refused.is_err());
    assert_eq!(converted, 0, "converted audio that could never fit");
    unchanged(&s, &before, 0, 0);
    assert!(!s.editor.can_undo());
    assert_eq!(control.progress().phase, AudioBatchPhase::Failed);
    for (path, allowance) in [(mixed, 96), (same, 32)] {
        let initial = s.resident_frames();
        capture(&s, vec![path])
            .with_pcm_frame_allowance(allowance)
            .run(&mut s, None, context)
            .unwrap();
        assert_eq!(s.resident_frames() - initial, allowance);
        assert!(s.undo());
    }
}

#[test]
fn over_budget_source_refuses_at_decode_before_converting_the_batch_member() {
    let files = Files::new();
    let first = files.wav("first.wav", 48_000, 32, 8192);
    let next = files.wav("next.wav", 48_000, 33, -8192);
    let mut s = session();
    let before = s.project().clone();
    let op = capture(&s, vec![first, next.clone()]).with_pcm_frame_allowance(64);
    let control = op.control();
    let mut converting_second = false;
    let refused = op.run(&mut s, None, || {
        let progress = control.progress();
        converting_second |= progress.member == 2 && progress.phase == AudioBatchPhase::Converting;
        context()
    });
    assert!(
        !converting_second,
        "source PCM exceeded its remaining allowance during decode"
    );
    assert!(matches!(
        refused,
        Err(AudioBatchError::Member {
            member: 2,
            path,
            source: SessionError::Media(hex_media::ImportError::LimitExceeded(
                "remaining resident audio frames"
            )),
        }) if path == next
    ));
    unchanged(&s, &before, 0, 0);
    assert!(!s.editor.can_undo());
    assert_eq!(control.progress().completed_members, 1);
    assert!(control.live_waveform().is_none());
}

#[test]
fn real_compile_failure_drops_staged_batch_and_preserves_history() {
    let files = Files::new();
    let good = files.wav("good.wav", 48_000, 3, 1);
    let mut s = session();
    let track = match s
        .editor
        .execute(hex_project::Command::from(
            hex_project::TrackCommand::AddTrack {
                name: "target".into(),
            },
        ))
        .unwrap()
    {
        Created::Track(id) => id,
        _ => panic!(),
    };
    let state = hex_lattice_contract::NativeDeviceState::new(
        hex_lattice_contract::DeviceTypeId::from_static("test.unregistered.decode.batch"),
        1,
        Vec::new(),
    )
    .unwrap();
    s.editor
        .execute(hex_project::Command::from(
            hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state,
            },
        ))
        .unwrap();
    let before = s.project().clone();
    let op = capture(&s, vec![good]);
    let control = op.control();
    assert!(matches!(
        op.run(&mut s, None, context),
        Err(AudioBatchError::Session(SessionError::Engine(_)))
    ));
    unchanged(&s, &before, 0, 0);
    assert!(s.editor.can_undo());
    assert_eq!(control.progress().phase, AudioBatchPhase::Failed);
}

#[test]
fn metadata_heavy_small_wave_reports_the_codec_limit_for_the_failed_member() {
    let files = Files::new();
    let path = files.0.join("Metadata.WAV");
    let mut bytes = header(48_000, 1);
    bytes.extend_from_slice(&0_i16.to_le_bytes());
    // Each empty RIFF padding chunk is valid. Together they exceed the
    // resident parser's metadata bound while the file contains only one frame.
    for _ in 0..4096 {
        bytes.extend_from_slice(b"JUNK\0\0\0\0");
    }
    let extent = u32::try_from(bytes.len() - 8).unwrap();
    bytes[4..8].copy_from_slice(&extent.to_le_bytes());
    fs::write(&path, &bytes).unwrap();
    let mut s = session();
    let before = s.project().clone();
    let error = capture(&s, vec![path.clone()])
        .run(&mut s, None, context)
        .err()
        .unwrap();
    let message = hex_storage::text::plain(&error.to_string());
    assert!(message.contains("chunk headers"), "{message}");
    assert!(message.contains("Metadata.WAV"), "{message}");
    assert!(
        matches!(error, AudioBatchError::Member { member: 1, path: failed, .. } if failed == path)
    );
    unchanged(&s, &before, 0, 0);
    assert!(!s.editor.can_undo());
}

#[test]
fn sparse_oversized_actual_files_enforce_file_and_source_frame_limits() {
    let files = Files::new();
    let bytes = files.0.join("bytes.wav");
    fs::File::create(&bytes)
        .unwrap()
        .set_len((crate::resident_import::IMPORT_FILE_LIMIT as u64) + 1)
        .unwrap();
    let frames = files.0.join("frames.wav");
    fs::write(&frames, header(48_000, (SOURCE_FRAMES as u32) + 1)).unwrap();
    fs::OpenOptions::new()
        .write(true)
        .open(&frames)
        .unwrap()
        .set_len(44 + 2 * ((SOURCE_FRAMES as u64) + 1))
        .unwrap();
    for path in [bytes, frames] {
        let mut s = session();
        let before = s.project().clone();
        assert!(matches!(
            capture(&s, vec![path]).run(&mut s, None, context),
            Err(AudioBatchError::Member {
                source: SessionError::Media(hex_media::ImportError::LimitExceeded(_)),
                ..
            })
        ));
        unchanged(&s, &before, 0, 0);
    }
}

#[test]
fn cancellation_and_commit_arbitration_have_one_winner() {
    for _ in 0..64 {
        let control = Arc::new(AudioBatchControl::new(1).unwrap());
        let cancel = Arc::clone(&control);
        let thread = std::thread::spawn(move || cancel.request_cancel());
        let commit = control.claim_commit();
        let answer = thread.join().unwrap();
        match answer {
            AudioBatchCancel::Requested => assert!(commit.is_err()),
            AudioBatchCancel::TooLate => assert!(commit.is_ok()),
            _ => panic!("unexpected arbitration result"),
        }
    }
}

#[test]
fn admission_rejects_empty_oversized_and_busy_payloads_without_io() {
    let s = session();
    assert!(AudioBatchImport::capture(Vec::new(), destination(), &s, context()).is_err());
    assert!(
        AudioBatchImport::capture(
            vec![Path::new("missing.wav").to_owned(); hex_project::MAX_ASSETS + 1],
            destination(),
            &s,
            context()
        )
        .is_err()
    );
    assert!(
        AudioBatchImport::capture(
            vec![PathBuf::from("missing.wav")],
            destination(),
            &s,
            AudioBatchContext {
                active_gesture: true,
                ..context()
            }
        )
        .is_err()
    );
}

#[test]
fn real_lane_batch_and_duplicate_payload_preserve_existing_placement_contract() {
    // At 48 kHz and 120 BPM the minimum retained 1/64 note is 1,500 frames.
    // The incoming clips themselves are never pruned as overwrite remnants.
    for (prefix, suffix, retain) in [(2, 16, false), (1_500, 1_500, true)] {
        let files = Files::new();
        let original = files.wav("original.wav", 48_000, prefix + 12 + suffix, 1);
        let incoming = files.wav("incoming.wav", 24_000, 3, 2);
        let mut s = session();
        let (initial, _) = capture(&s, vec![original])
            .run(&mut s, None, context)
            .unwrap();
        let track = match initial[0] {
            Created::Imported { track, .. } => track,
            _ => panic!(),
        };
        let before = s.project().clone();
        let start = 8 + u64::from(prefix);
        let op = AudioBatchImport::capture(
            vec![incoming.clone(), incoming],
            AudioBatchDestination::Track { track, start },
            &s,
            context(),
        )
        .unwrap();
        let (created, _) = op.run(&mut s, None, context).unwrap();
        assert_ne!(asset(created[0]), asset(created[1]));
        let after = s.project().track(track).unwrap().clips().to_vec();
        let mut intervals: Vec<_> = after
            .iter()
            .map(|c| (c.start(), c.duration(), c.source_offset(), c.asset()))
            .collect();
        intervals.sort_by_key(|row| row.0);
        let mut expected = vec![
            (start, 6, 0, asset(created[0])),
            (start + 6, 6, 0, asset(created[1])),
        ];
        if retain {
            expected.insert(0, (8, u64::from(prefix), 0, asset(initial[0])));
            expected.push((
                start + 12,
                u64::from(suffix),
                u64::from(prefix) + 12,
                asset(initial[0]),
            ));
        }
        assert_eq!(intervals, expected);
        assert!(s.undo());
        assert_eq!(
            s.project().track(track).unwrap().clips(),
            before.track(track).unwrap().clips()
        );
        assert!(s.redo());
        assert_eq!(s.project().track(track).unwrap().clips(), after);
    }
}

#[test]
fn cancel_or_refuse_during_source_open_stops_the_resident_reader() {
    struct InterruptOnOpen<'a> {
        path: &'a Path,
        control: &'a AudioBatchControl,
        refuse: bool,
    }

    impl AsRef<Path> for InterruptOnOpen<'_> {
        fn as_ref(&self) -> &Path {
            if self.refuse {
                self.control.refuse();
            } else {
                assert_eq!(self.control.request_cancel(), AudioBatchCancel::Requested);
            }
            self.path
        }
    }

    let files = Files::new();
    let path = files.wav("source.wav", 48_000, 32, 8192);
    let s = session();
    for refuse in [false, true] {
        let job = capture(&s, vec![path.clone()]);
        assert_eq!(job.decode_resident_source(&path, 32).unwrap().frames(), 32);
        let source = InterruptOnOpen {
            path: &path,
            control: &job.control,
            refuse,
        };
        assert!(matches!(
            job.decode_resident_source(source, 32),
            Err(hex_media::ImportError::Cancelled)
        ));
    }
}

#[test]
fn interrupted_resampling_stops_between_windows_without_committing_the_batch() {
    let files = Files::new();
    let path = files.wav("long.wav", 24_000, 80_000, 0);
    for cancel in [true, false] {
        let mut s = session();
        let before = s.project().clone();
        let op = capture(&s, vec![path.clone()]);
        let control = op.control();
        let mut observed = None;
        let result = op.run(&mut s, None, || {
            let progress = control.progress();
            let mut active = context();
            if progress.phase == AudioBatchPhase::Converting && progress.member_progress > 0 {
                observed.get_or_insert(progress.member_progress);
                if cancel {
                    control.request_cancel();
                } else {
                    active.project_generation += 1;
                }
            }
            active
        });
        assert!(matches!(
            (cancel, result),
            (true, Err(AudioBatchError::Canceled)) | (false, Err(AudioBatchError::ContextChanged))
        ));
        let stopped_at = observed.expect("observed mixed-rate conversion");
        assert!(
            stopped_at < 950,
            "completed all output windows before checking: {stopped_at}"
        );
        assert_eq!(control.progress().member_progress, stopped_at);
        unchanged(&s, &before, 0, 0);
        assert!(!s.editor.can_undo());
        assert!(control.live_waveform().is_none());
    }
}

#[test]
fn cancel_request_is_observed_after_decode_and_conversion_boundaries() {
    let files = Files::new();
    let path = files.wav("good.wav", 24_000, 6, 1);
    for target in [AudioBatchPhase::Decoding, AudioBatchPhase::Converting] {
        let mut s = session();
        let before = s.project().clone();
        let op = capture(&s, vec![path.clone()]);
        let control = op.control();
        let mut seen = 0;
        let result = op.run(&mut s, None, || {
            if control.progress().phase == target {
                seen += 1;
                if seen == 2 {
                    assert_eq!(control.request_cancel(), AudioBatchCancel::Requested);
                }
            }
            context()
        });
        assert_eq!(seen, 2);
        assert!(matches!(result, Err(AudioBatchError::Canceled)));
        unchanged(&s, &before, 0, 0);
        assert_eq!(control.progress().phase, AudioBatchPhase::Canceled);
    }
}

mod console;

#[test]
fn a_full_resident_catalog_accepts_unchanged_placements_and_refuses_new_assets_atomically() {
    let files = Files::new();
    let path = files.wav("loop.wav", 48_000, 8, 8192);
    let fresh = files.wav("new.wav", 48_000, 8, -8192);
    let mut seed = session();
    let first = capture(&seed, vec![path.clone()])
        .run(&mut seed, None, context)
        .unwrap();
    let Created::Imported { track, asset, .. } = first.0[0] else {
        panic!("expected import");
    };
    // Loaded projects can contain earlier imports without a saved file identity.
    let mut snapshot = seed.project().snapshot();
    let template = snapshot.assets[0].clone();
    while snapshot.assets.len() < hex_project::MAX_ASSETS {
        let mut row = template.clone();
        row.id = snapshot.next_id;
        snapshot.next_id += 1;
        snapshot.assets.push(row);
    }
    let project = Project::from_snapshot(snapshot).unwrap();
    let resident = &seed.media[&asset];
    let members = project
        .assets()
        .map(|row| {
            (
                row.id(),
                PreparedImport {
                    path: row.path().to_owned(),
                    source_sample_rate: row.source_sample_rate(),
                    source_frames: row.source_frames(),
                    conversion_version: row.conversion_version(),
                    source_audio: resident.source_audio.clone(),
                    audio: resident.audio.clone(),
                    waveform: Arc::clone(&resident.waveform),
                    file_identity: (row.id() == asset)
                        .then_some(resident.file_identity)
                        .flatten(),
                },
            )
        })
        .collect();
    let mut full = Session::from_prepared(project, 8, 64, members).unwrap();
    let dest = AudioBatchDestination::Track { track, start: 100 };
    let relative = vec![PathBuf::from("loop.wav")];
    assert!(AudioBatchImport::capture(relative.clone(), dest, &full, context()).is_ok());
    let dotted = path.parent().unwrap().join(".").join("loop.wav");
    assert!(AudioBatchImport::capture(vec![dotted], dest, &full, context()).is_ok());
    assert!(AudioBatchImport::capture(vec![fresh.clone()], dest, &full, context()).is_err());
    for count in [1, 2] {
        let job =
            AudioBatchImport::capture(vec![path.clone(); count], dest, &full, context()).unwrap();
        let (created, _) = job.run(&mut full, None, context).unwrap();
        assert_eq!(created.len(), count);
        assert!(
            created.iter().all(
                |created| matches!(created, Created::Imported {asset: id, ..} if asset == *id)
            )
        );
        let clips = full.project().track(track).unwrap().clips();
        assert_eq!(clips.len(), count + 1);
        assert_eq!(clips[1].start(), 100);
        assert_eq!(full.media.len(), hex_project::MAX_ASSETS);
        assert!(full.undo());
    }
    let before = full.project().clone();
    let frames = full.resident_frames();
    assert_eq!(before.track(track).unwrap().clips().len(), 1);
    let mixed = AudioBatchImport::capture(vec![path.clone(), fresh], dest, &full, context())
        .and_then(|job| job.run(&mut full, None, context));
    assert!(mixed.is_err());
    unchanged(&full, &before, hex_project::MAX_ASSETS, frames);
    files.wav("loop.wav", 48_000, 9, -8192);
    let replaced = AudioBatchImport::capture(vec![path], dest, &full, context())
        .and_then(|job| job.run(&mut full, None, context));
    assert!(replaced.is_err());
    unchanged(&full, &before, hex_project::MAX_ASSETS, frames);
    assert!(full.redo());
    assert_eq!(full.project().track(track).unwrap().clips().len(), 3);
    // An unresolved relative path needs at least one resident with a usable identity.
    full.media.get_mut(&asset).unwrap().file_identity = None;
    assert!(AudioBatchImport::capture(relative, dest, &full, context()).is_err());
}

#[test]
fn unchanged_single_file_reuses_the_waveform_and_pcm_at_zero_spare_frames() {
    let files = Files::new();
    let path = files.wav("Snare.WAV", 24_000, 32, 8192);
    let mut s = session();
    let first = capture(&s, vec![path.clone()])
        .run(&mut s, None, context)
        .unwrap();
    let Created::Imported { track, asset, .. } = first.0[0] else {
        panic!("import");
    };
    let original = s.project().clone();
    let frames = s.resident_frames();
    let waveform = s.waveform(asset).unwrap();
    let repeat = |s: &Session| {
        AudioBatchImport::capture(
            vec![path.clone()],
            AudioBatchDestination::Track { track, start: 100 },
            s,
            context(),
        )
        .unwrap()
        .with_pcm_frame_allowance(0)
    };
    let job = repeat(&s);
    let control = job.control();
    let (created, _) = job
        .run_with_storage_admission(&mut s, Some(&first.1), context, |session, staged| {
            assert_eq!(control.live_waveform().unwrap().total_frames, 64);
            assert_eq!(staged.len(), 1);
            assert!(
                staged[0]
                    .audio
                    .shares_pcm_with(session.audio(asset).unwrap())
            );
            assert!(Arc::ptr_eq(&staged[0].waveform, &waveform));
            Ok(())
        })
        .unwrap();
    assert!(matches!(created[0], Created::Imported { asset: reused, .. } if reused == asset));
    assert_eq!(s.resident_frames(), frames);
    assert_eq!(s.project().track(track).unwrap().clips().len(), 2);
    assert!(control.live_waveform().is_none());
    assert_eq!(control.progress().phase, AudioBatchPhase::Completed);
    assert!(s.undo());
    assert_eq!(s.project().track(track), original.track(track));
    files.wav("Snare.WAV", 24_000, 33, -8192);
    let before = s.project().clone();
    assert!(repeat(&s).run(&mut s, None, context).is_err());
    unchanged(&s, &before, 1, frames);
}

#[test]
fn captured_new_track_gain_survives_decode_reuse_and_leaves_existing_tracks_unchanged() {
    let files = Files::new();
    let path = files.wav("gain.wav", 48_000, 64, 8192);
    let mut s = session();
    let run = |s: &mut Session, destination, gain| {
        let op = AudioBatchImport::capture_with_control(
            vec![path.clone()],
            destination,
            s,
            context(),
            Arc::new(AudioBatchControl::new(1).unwrap()),
            crate::import_batch::AudioImportOptions {
                new_track_gain: Some(gain),
                ..Default::default()
            },
        )
        .unwrap();
        op.run(s, None, context).unwrap().0[0]
    };
    let Created::Imported {
        track: first,
        asset: first_asset,
        ..
    } = run(&mut s, destination(), 0.25)
    else {
        panic!("first import")
    };
    assert_eq!(s.project().track(first).unwrap().gain(), 0.25);
    let frames = s.resident_frames();
    let before = s.project().clone();
    let Created::Imported {
        track: second,
        asset: second_asset,
        ..
    } = run(&mut s, destination(), 0.5)
    else {
        panic!("reuse")
    };
    assert_eq!(
        first_asset, second_asset,
        "the same resident media is reused"
    );
    assert_eq!(s.resident_frames(), frames);
    assert_eq!(s.project().track(first).unwrap().gain(), 0.25);
    assert_eq!(s.project().track(second).unwrap().gain(), 0.5);
    let after = s.project().clone();
    assert!(s.undo());
    assert_eq!(s.project().tracks().len(), before.tracks().len());
    assert!(s.redo());
    assert_eq!(s.project(), &after);
    run(
        &mut s,
        AudioBatchDestination::Track {
            track: first,
            start: 100,
        },
        0.9,
    );
    assert_eq!(s.project().track(first).unwrap().gain(), 0.25);
    let before_invalid = s.project().clone();
    for gain in [f32::NAN, f32::INFINITY, -0.1, 2.1] {
        assert!(
            AudioBatchImport::capture_with_control(
                vec![path.clone()],
                destination(),
                &s,
                context(),
                Arc::new(AudioBatchControl::new(1).unwrap()),
                crate::import_batch::AudioImportOptions {
                    new_track_gain: Some(gain),
                    ..Default::default()
                },
            )
            .is_err()
        );
        assert_eq!(s.project(), &before_invalid);
        assert_eq!(s.resident_frames(), frames);
    }
}

#[test]
fn stale_import_cannot_retire_a_completed_or_claimed_control() {
    let files = Files::new();
    let path = files.wav("winner.wav", 48000, 64, 2048);
    let mut s = session();
    let first = capture(&s, vec![path.clone()]);
    let control = first.control();
    let stale = AudioBatchImport::capture_with_control(
        vec![path.clone()],
        destination(),
        &s,
        context(),
        Arc::clone(&control),
        Default::default(),
    )
    .unwrap();
    first.run(&mut s, None, context).unwrap();
    let completed = control.progress();
    assert_eq!(completed.phase, AudioBatchPhase::Completed);
    let project = s.project().clone();
    assert!(stale.run(&mut s, None, context).is_err());
    assert_eq!(
        control.progress(),
        completed,
        "stale job rewrote the completed import"
    );
    unchanged(&s, &project, 1, 64);
    let stale = capture(&s, vec![path]);
    let control = stale.control();
    control.claim_commit().unwrap();
    let claimed = control.progress();
    assert!(stale.run(&mut s, None, context).is_err());
    assert_eq!(control.progress(), claimed);
    unchanged(&s, &project, 1, 64);
}

#[test]
fn refused_import_ignores_late_background_waveform_publication() {
    let files = Files::new();
    let path = files.wav("late.wav", 48000, 64, 2048);
    let s = session();
    let job = capture(&s, vec![path]);
    let control = job.control();
    let pending = BackgroundAudioRead::new(job, &s).unwrap();
    let bins = [[hex_media::waveform::Peak {
        min: -0.5,
        max: 0.5,
    }; 2]];
    control.publish_live_waveform(0, 1, 64, &bins, true);
    assert!(control.live_waveform().is_some());
    control.refuse();
    let revision = control.live_waveform_revision();
    let refused_progress = control.progress();
    drop(pending.read());
    assert_eq!(
        control.progress(),
        refused_progress,
        "retired read advanced member progress"
    );
    // An in-flight prefix can also reach the publisher after terminal cleanup.
    control.publish_live_waveform(0, 1, 64, &bins, true);
    assert!(
        control.live_waveform().is_none(),
        "retired import republished a waveform"
    );
    assert_eq!(control.live_waveform_revision(), revision);
    assert_eq!(control.progress().phase, AudioBatchPhase::Failed);
}

#[test]
fn cancel_request_keeps_the_last_displayed_prefix_until_terminal_cleanup() {
    let control = AudioBatchControl::new(1).unwrap();
    let bins = [[hex_media::waveform::Peak {
        min: -0.5,
        max: 0.25,
    }; 2]; 2];
    control.publish_live_waveform(0, 2, 64, &bins[..1], true);
    let prefix = control.live_waveform().unwrap();
    let revision = control.live_waveform_revision();
    assert_eq!(control.request_cancel(), AudioBatchCancel::Requested);
    control.publish_live_waveform(0, 2, 64, &bins, true);
    assert_eq!(control.live_waveform().unwrap(), prefix);
    assert_eq!(control.live_waveform_revision(), revision);
    control.refuse();
    assert_eq!(control.progress().phase, AudioBatchPhase::Canceled);
    assert!(control.live_waveform().is_none());
}

#[test]
fn single_file_window_progress_stays_monotonic_and_preserves_cancel() {
    let control = AudioBatchControl::new(4096).unwrap();
    let mut previous = 0;
    for (phase, done) in [
        (AudioBatchPhase::Verifying, 1),
        (AudioBatchPhase::Verifying, 2),
        (AudioBatchPhase::Waveform, 0),
        (AudioBatchPhase::Waveform, 1),
        (AudioBatchPhase::Waveform, 2),
    ] {
        control.report_work(phase, 4095, done, 2, true);
        let progress = control.progress();
        assert_eq!(progress.phase, phase);
        assert_eq!((progress.member, progress.completed_members), (4096, 4095));
        assert!((previous..1000).contains(&progress.member_progress));
        previous = progress.member_progress;
    }
    assert_eq!(previous, 999);
    control.request_cancel();
    assert!(control.progress().cancellation_requested);
}

#[test]
fn restored_live_waveform_keeps_stereo_extrema_in_exact_and_uneven_bins() {
    for count in [2048, 2051, 3072] {
        let frames: Vec<_> = (0..count)
            .map(|i| [(i % 17) as f32 / 16.0, -((i % 13) as f32) / 12.0])
            .collect();
        let audio = hex_engine::Audio::new(48000, frames.clone()).unwrap();
        let summary = hex_media::waveform::summarize(&audio, count).unwrap();
        let control = AudioBatchControl::new(1).unwrap();
        control.publish_live_waveform_summary(0, &summary);
        let restored = control.live_waveform().unwrap();
        assert_eq!(restored.bins.len(), MAX_LIVE_WAVEFORM_BINS);
        assert!(!restored.identical_channels);
        for (i, pair) in restored.bins.iter().enumerate() {
            let span = &frames
                [i * count / MAX_LIVE_WAVEFORM_BINS..(i + 1) * count / MAX_LIVE_WAVEFORM_BINS];
            for (channel, peak) in pair.iter().enumerate() {
                assert_eq!(
                    peak.min,
                    span.iter()
                        .map(|frame| frame[channel])
                        .fold(f32::INFINITY, f32::min)
                );
                assert_eq!(
                    peak.max,
                    span.iter()
                        .map(|frame| frame[channel])
                        .fold(f32::NEG_INFINITY, f32::max)
                );
            }
        }
        control.publish_live_waveform(0, count, count as u64, &summary.bins()[..count / 2], false);
        let partial = control.live_waveform().unwrap();
        assert_eq!(partial.bins.as_ref(), &restored.bins[..partial.bins.len()]);
    }
}

#[test]
fn live_waveform_streams_prefix_peaks_for_single_pass_resampled_and_resident_imports() {
    use hex_media::waveform::Peak;
    let files = Files::new();
    // 40,000 mono 16-bit frames (~80 KiB) spans multiple read windows and produces 1024 bins.
    let identity_path = files.wav("identity.wav", 48_000, 40_000, 12_000);
    let resampled_path = files.wav("resampled.wav", 24_000, 20_000, -10_000);

    let limits = hex_media::VerifiedWavReaderLimits::new(
        hex_media::WavReaderLimits::new(16 * 1024 * 1024, 1_000_000, 64, 4096),
        64 * 1024,
    );

    // 1. Single-pass identity-rate WAV streams monotonically growing exact prefix bins.
    let mut single_pass_snapshots: Vec<(usize, Vec<[Peak; 2]>)> = Vec::new();
    let single_source = crate::VerifiedAudioFile::inspect_with_waveform_and_peaks(
        identity_path.clone(),
        crate::audio_sources::VerifiedAudioInspectOptions {
            project_rate: 48_000,
            conversion: None,
            limits,
            prepare_waveform: true,
            dense: false,
        },
        || false,
        |_, _| {},
        |peaks| {
            single_pass_snapshots.push((peaks.total_bins(), peaks.completed_bins().to_vec()));
        },
    )
    .unwrap();
    let final_single = single_source
        .cached_waveform()
        .expect("single-pass waveform");
    assert!(
        single_pass_snapshots.len() >= 2,
        "expected incremental prefix updates, got {}",
        single_pass_snapshots.len()
    );
    let mut prev_len = 0;
    for (total, bins) in &single_pass_snapshots {
        assert_eq!(*total, final_single.bins().len());
        assert!(bins.len() > prev_len && bins.len() <= *total);
        assert_eq!(bins.as_slice(), &final_single.bins()[..bins.len()]);
        prev_len = bins.len();
    }
    assert_eq!(prev_len, final_single.bins().len());

    // 2. Resampled WAV streams monotonically growing exact prefix bins via prepare_waveform.
    let mut resampled_snapshots: Vec<(usize, Vec<[Peak; 2]>)> = Vec::new();
    let mut resampled_source = crate::VerifiedAudioFile::inspect_with_waveform_and_peaks(
        resampled_path.clone(),
        crate::audio_sources::VerifiedAudioInspectOptions {
            project_rate: 48_000,
            conversion: None,
            limits,
            prepare_waveform: true,
            dense: false,
        },
        || false,
        |_, _| {},
        |_| {},
    )
    .unwrap();
    assert!(resampled_source.cached_waveform().is_none());
    resampled_source
        .prepare_waveform_with_progress_and_peaks(
            false,
            || false,
            |_, _| {},
            |peaks| {
                resampled_snapshots.push((peaks.total_bins(), peaks.completed_bins().to_vec()));
            },
        )
        .unwrap();
    let final_resampled = resampled_source
        .cached_waveform()
        .expect("resampled waveform");
    assert!(
        resampled_snapshots.len() >= 2,
        "expected incremental resampled prefix updates, got {}",
        resampled_snapshots.len()
    );
    let mut prev_len = 0;
    for (total, bins) in &resampled_snapshots {
        assert_eq!(*total, final_resampled.bins().len());
        assert!(bins.len() > prev_len && bins.len() <= *total);
        assert_eq!(bins.as_slice(), &final_resampled.bins()[..bins.len()]);
        prev_len = bins.len();
    }
    assert_eq!(prev_len, final_resampled.bins().len());

    // 3. BackgroundAudioRead populates AudioBatchControl::live_waveform() for file-backed reads,
    //    and terminal completion/refusal clears it.
    let reservation = crate::SourcePlanReservation {
        reader: limits,
        max_retained_sources: 16,
        max_path_bytes: 16 * 1024,
        max_manifest_bytes: 64 * 1024,
    };
    let s_verified = Session::new_with_audio_mode(
        48_000,
        16,
        100, // force file-backed path for 40,000-frame WAV
        crate::DocumentAudioMode::Resident,
        Some(reservation),
    )
    .unwrap();
    let op = capture(&s_verified, vec![identity_path.clone()]);
    let control = op.control();
    assert_eq!(control.live_waveform_revision(), 0);
    assert!(control.live_waveform().is_none());
    let bg = BackgroundAudioRead::new(op, &s_verified).unwrap();
    let _install_req = bg.read();
    assert!(control.live_waveform_revision() >= 1);
    let preview = control
        .live_waveform()
        .expect("live waveform published during background read");
    assert_eq!(preview.member_index, 0);
    assert_eq!(preview.total_frames, 40_000);
    assert_eq!(final_single.bins().len(), 40_000);
    assert_eq!(preview.total_bins, MAX_LIVE_WAVEFORM_BINS);
    assert_eq!(preview.bins.len(), MAX_LIVE_WAVEFORM_BINS);
    assert!(preview.identical_channels);
    // Partial prefix downsampling emits strictly completed display bins (zero fabricated trailing bins).
    control.publish_live_waveform(0, 40_000, 40_000, &final_single.bins()[..20_000], true);
    let half_preview = control.live_waveform().expect("half preview");
    assert_eq!(half_preview.total_bins, MAX_LIVE_WAVEFORM_BINS);
    assert_eq!(half_preview.bins.len(), MAX_LIVE_WAVEFORM_BINS / 2);
    // Refusal clears the live preview and bumps revision.
    let rev_before_refuse = control.live_waveform_revision();
    control.refuse();
    assert!(control.live_waveform().is_none());
    assert!(control.live_waveform_revision() > rev_before_refuse);

    // 4. Resident multi-member import publishes bounded previews before commit and clears on completion.
    let mut s_resident = session();
    let small_a = files.wav("small_a.wav", 48_000, 2048, 8192);
    let small_b = files.wav("small_b.wav", 48_000, 2048, -4096);
    let op = capture(&s_resident, vec![small_a, small_b]);
    let control = op.control();
    let mut saw_member_0 = false;
    let mut saw_member_1 = false;
    op.run(&mut s_resident, None, || {
        if let Some(p) = control.live_waveform() {
            assert!(p.total_bins <= MAX_LIVE_WAVEFORM_BINS);
            assert_eq!(p.bins.len(), p.total_bins);
            assert_eq!(p.total_frames, 2048);
            if p.member_index == 0 {
                saw_member_0 = true;
            } else if p.member_index == 1 {
                saw_member_1 = true;
            }
        }
        context()
    })
    .unwrap();
    assert!(saw_member_0 && saw_member_1);
    assert!(control.live_waveform().is_none());
    assert_eq!(control.progress().phase, AudioBatchPhase::Completed);
}

#[test]
fn spill_threshold_streams_pcm_while_preserving_full_resident_headroom_for_adpcm() {
    let files = Files::new();
    let pcm = files.wav("pcm.wav", 48_000, 16, 4096);
    // Tiny valid IMA ADPCM WAV (2 blocks = 1,010 frames): resident-only encoding.
    let adpcm = {
        const ALIGN: u32 = 256;
        const SAMPLES_PER_BLOCK: u32 = (ALIGN - 4) * 2 + 1;
        let blocks = 2_u32;
        let data = blocks * ALIGN;
        let path = files.0.join("tiny_adpcm.wav");
        let mut bytes = Vec::from(*b"RIFF");
        bytes.extend_from_slice(&(40 + data).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&20_u32.to_le_bytes());
        bytes.extend_from_slice(&0x11_u16.to_le_bytes());
        bytes.extend_from_slice(&1_u16.to_le_bytes());
        bytes.extend_from_slice(&48_000_u32.to_le_bytes());
        bytes.extend_from_slice(&(48_000 * ALIGN / SAMPLES_PER_BLOCK).to_le_bytes());
        bytes.extend_from_slice(&(ALIGN as u16).to_le_bytes());
        bytes.extend_from_slice(&4_u16.to_le_bytes());
        bytes.extend_from_slice(&2_u16.to_le_bytes());
        bytes.extend_from_slice(&(SAMPLES_PER_BLOCK as u16).to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data.to_le_bytes());
        bytes.resize(bytes.len() + data as usize, 0);
        std::fs::write(&path, bytes).unwrap();
        path
    };

    let reservation = crate::SourcePlanReservation {
        reader: hex_media::VerifiedWavReaderLimits::new(
            hex_media::WavReaderLimits::new(
                crate::MAX_STREAMED_FILE_BYTES,
                crate::MAX_STREAMED_SOURCE_FRAMES,
                4_096,
                4_096,
            ),
            256 * 1024,
        ),
        max_retained_sources: 16,
        max_path_bytes: 16 * 1024,
        max_manifest_bytes: 256 * 1024,
    };
    let mut s = Session::new_with_audio_mode(
        48_000,
        16,
        32_000_000,
        crate::DocumentAudioMode::Resident,
        Some(reservation),
    )
    .unwrap();
    // Simulate a session already at the 8M working-set spill threshold while
    // retaining 24M frames of true resident capacity.
    s.resident_frames = RETAINED_FRAMES;

    // 1. Both single-file planning and batch import spill a streamable PCM WAV
    //    to verified file backing without consuming resident PCM.
    assert!(
        s.plan_file_import(&pcm).unwrap().is_some(),
        "single-file import must spill streamable PCM past the 8M working-set threshold"
    );
    let op = capture(&s, vec![pcm.clone()]);
    op.run(&mut s, None, context).unwrap();
    assert_eq!(s.resident_frames(), RETAINED_FRAMES);
    assert_eq!(s.verified_sources.len(), 1);

    // 2. A resident-only ADPCM WAV must fall back to the remaining 24M resident
    //    capacity rather than failing with "resident audio frame limit reached".
    assert!(
        s.plan_file_import(&adpcm).unwrap().is_none(),
        "resident-only ADPCM must fall back to resident decode while capacity remains"
    );
    let op = capture(&s, vec![adpcm]);
    op.run(&mut s, None, context).unwrap();
    assert_eq!(s.resident_frames(), RETAINED_FRAMES + 1_010);
}
