use super::*;
use hex_project::{Command, Created, Editor};

fn fixture() -> (Arc<PreparedRevision>, [Stem; 2]) {
    let mut editor = Editor::new(hex_project::Project::new(48000).unwrap(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "dry".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let Created::Track(second) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "wet".into(),
        }))
        .unwrap()
    else {
        panic!("second track")
    };
    let revision = Arc::new(
        PreparedRevision::prepare(
            editor.project(),
            &std::collections::BTreeMap::new(),
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    (
        revision,
        [
            Stem {
                id: OutputCaptureId::Track(track),
                name: "dry".into(),
            },
            Stem {
                id: OutputCaptureId::Track(second),
                name: "wet".into(),
            },
        ],
    )
}

#[test]
fn conflicting_stem_labels_for_one_owner_are_rejected_before_preroll() {
    let dir = crate::test_temp::TempDir::new("hex-stem-duplicate");
    let (revision, mut stems) = fixture();
    stems[1].id = stems[0].id;
    let control = ExportControl::default();
    let result = render_stems_with_hook(
        &dir.join("batch"),
        revision,
        48_000,
        257,
        &stems,
        &control,
        || panic!("unexpected staging"),
    );
    assert!(matches!(
        result,
        Err(ExportError::Invalid("invalid stem owner selection"))
    ));
    assert_eq!(control.progress().processed_frames, 0);
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn every_stem_file_uses_the_selected_export_format() {
    let parent = crate::test_temp::TempDir::new("hex-stems-format");
    let (revision, stems) = fixture();
    for (format, tag, bits) in [
        (ExportFormat::Pcm16, 1_u16, 16_u16),
        (ExportFormat::Pcm24, 1, 24),
        (ExportFormat::Float32, 3, 32),
    ] {
        let path = parent.join(format!("{format:?}"));
        let report = crate::render_prepared_with_policy(crate::ExportJobSpec {
            path: &path,
            revision: Arc::clone(&revision),
            resources: None,
            start: 0,
            frames: 257,
            signal: ExportSignal::Stems(stems.to_vec()),
            format,
            control: &ExportControl::default(),
            publication: &Publication::CreateNew,
        })
        .unwrap();
        assert_eq!(report.data_bytes, 257 * u64::from(format.frame_bytes()));
        assert_eq!(report.clipped_samples, 0);
        for stem in &stems {
            let bytes = fs::read(path.join(filename(stem, format))).unwrap();
            let header = format.header_bytes() as usize;
            assert_eq!(bytes.len(), header + 257 * format.frame_bytes() as usize);
            let word = |at: usize| u16::from_le_bytes([bytes[at], bytes[at + 1]]);
            assert_eq!(
                (word(20), word(32), word(34)),
                (tag, format.frame_bytes() as u16, bits)
            );
            assert_eq!(&bytes[header - 8..header - 4], b"data");
            assert!(
                bytes[header..].iter().all(|byte| *byte == 0),
                "silent stems"
            );
        }
    }
}

#[test]
fn changed_staged_batch_never_publishes_or_removes_foreign_files() {
    let (revision, stems) = fixture();
    for change in ["missing", "short", "extra", "replace", "rewrite"] {
        let dir = crate::test_temp::TempDir::new("hex-stems-change");
        let path = dir.path().join("out");
        let mut foreign = None;
        let mut rewritten = None;
        let result = render_stems_with_hook(
            &path,
            Arc::clone(&revision),
            0,
            257,
            &stems,
            &ExportControl::default(),
            || {
                let stage = fs::read_dir(dir.path())
                    .unwrap()
                    .next()
                    .unwrap()
                    .unwrap()
                    .path();
                let stem = fs::read_dir(&stage)
                    .unwrap()
                    .next()
                    .unwrap()
                    .unwrap()
                    .path();
                match change {
                    "rewrite" => {
                        let mut file = OpenOptions::new().write(true).open(&stem).unwrap();
                        file.write_all(b"keep").unwrap();
                        file.set_modified(
                            std::time::UNIX_EPOCH + std::time::Duration::from_secs(1000),
                        )
                        .unwrap();
                        rewritten = Some(stem);
                    }
                    "missing" => fs::remove_file(stem).unwrap(),
                    "short" => fs::write(stem, b"short").unwrap(),
                    "extra" => {
                        let other = stage.join("other");
                        fs::write(&other, b"keep").unwrap();
                        foreign = Some(other);
                    }
                    _ => {
                        fs::rename(&stem, dir.path().join("moved")).unwrap();
                        fs::write(&stem, b"keep").unwrap();
                        foreign = Some(stem);
                    }
                }
            },
        );
        assert!(result.is_err());
        assert!(!path.exists());
        if let Some(file) = rewritten {
            assert!(fs::read(file).unwrap().starts_with(b"keep"));
        }
        if let Some(other) = foreign {
            assert_eq!(fs::read(other).unwrap(), b"keep");
        }
    }
}

#[test]
fn cancelled_complete_staging_and_late_batch_collision_leave_no_partial_output() {
    let parent = crate::test_temp::TempDir::new("hex-stems-failure");
    let path = parent.join("batch");
    let neighbor = parent.join("unrelated");
    fs::write(&neighbor, b"preserve").unwrap();
    let (revision, stems) = fixture();
    let control = ExportControl::default();
    let result = render_stems_with_hook(
        &path,
        Arc::clone(&revision),
        0,
        257,
        &stems,
        &control,
        || {
            assert!(!path.exists());
            let stages: Vec<_> = fs::read_dir(&parent)
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .filter(|entry| entry.is_dir())
                .collect();
            assert_eq!(stages.len(), 1);
            let files: Vec<_> = fs::read_dir(&stages[0])
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect();
            assert_eq!(files.len(), 2);
            for stem in &stems {
                let staged = stages[0].join(filename(stem, ExportFormat::Pcm16));
                assert!(files.contains(&staged));
                let bytes = fs::read(staged).unwrap();
                assert_eq!(bytes.len(), 44 + 257 * 4);
                assert_eq!(&bytes[..4], b"RIFF");
                assert_eq!(&bytes[8..12], b"WAVE");
                assert_eq!(&bytes[36..40], b"data");
                assert_eq!(
                    u32::from_le_bytes(bytes[40..44].try_into().unwrap()),
                    257 * 4
                );
                assert!(bytes[44..].iter().all(|byte| *byte == 0));
            }
            assert!(control.cancel());
        },
    );
    assert!(matches!(result, Err(ExportError::Cancelled)));
    assert!(!path.exists());
    assert_eq!(fs::read(&neighbor).unwrap(), b"preserve");
    assert_eq!(fs::read_dir(&parent).unwrap().count(), 1);
    let result = render_stems_with_hook(
        &path,
        revision,
        0,
        257,
        &stems,
        &ExportControl::default(),
        || {
            fs::create_dir(&path).unwrap();
            fs::write(path.join("unrelated"), b"preserve").unwrap();
        },
    );
    assert!(result.is_err());
    assert_eq!(fs::read_dir(&parent).unwrap().count(), 2);
    assert_eq!(fs::read(path.join("unrelated")).unwrap(), b"preserve");
    assert_eq!(fs::read(&neighbor).unwrap(), b"preserve");
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn file_size_limit_cleans_all_staged_stems_without_publishing_a_batch() {
    const CHILD: &str = "HEX_STEMS_FILE_LIMIT_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let parent = crate::test_temp::TempDir::new("hex-stems-limit");
        let neighbor = parent.join("unrelated");
        fs::write(&neighbor, b"preserve").unwrap();
        let path = parent.join("batch");
        let mut editor = Editor::new(hex_project::Project::new(48_000).unwrap(), 8).unwrap();
        let mut stems = Vec::new();
        for name in ["first", "second"] {
            let Created::Track(track) = editor
                .execute(Command::from(hex_project::TrackCommand::AddTrack {
                    name: name.into(),
                }))
                .unwrap()
            else {
                panic!("track")
            };
            stems.push(Stem {
                id: OutputCaptureId::Track(track),
                name: name.into(),
            });
        }
        let revision = Arc::new(
            PreparedRevision::prepare(
                editor.project(),
                &std::collections::BTreeMap::new(),
                Arc::new(hex_devices::SineTable::new()),
                None,
            )
            .unwrap(),
        );
        let mid_write_frames = (crate::IO_BUFFER_BYTES / 4 + 1_024) as u64;
        let error = render_stems_new(
            &path,
            revision,
            0,
            mid_write_frames,
            &stems,
            &ExportControl::default(),
        )
        .unwrap_err();
        assert!(
            matches!(error, ExportError::Io { operation: "write staged stem samples", source }
            if source.kind() == io::ErrorKind::FileTooLarge)
        );
        assert!(!path.exists());
        assert_eq!(fs::read(&neighbor).unwrap(), b"preserve");
        assert_eq!(fs::read_dir(&parent).unwrap().count(), 1);
        return;
    }

    // Keep the limit and signal disposition inside the child process.
    let output = std::process::Command::new("/bin/sh")
        .args(["-c", "ulimit -f 1; trap '' XFSZ; exec \"$@\"", "_"])
        .arg(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "stems::tests::file_size_limit_cleans_all_staged_stems_without_publishing_a_batch",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "child failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
}

#[test]
fn large_wav_batches_keep_pcm_order_and_bound_file_access() {
    for count in [65, 128] {
        let root = crate::test_temp::TempDir::new("hex-stems-batch");
        let mut pool = StemFilePool::for_batch(64, count, IO_BUFFER_BYTES);
        for i in 0..count {
            pool.create_slot(root.join(format!("{i}"))).unwrap();
        }
        for block in 0..64u8 {
            for i in 0..count {
                pool.write_buffered(i, &[block ^ i as u8; 2048]).unwrap();
            }
        }
        for i in 0..count {
            pool.flush_pending(i).unwrap();
            let bytes = fs::read(&pool.slots[i].path).unwrap();
            assert_eq!(bytes.len(), 64 * 2048);
            for (block, chunk) in bytes.chunks_exact(2048).enumerate() {
                assert_eq!(chunk, &[block as u8 ^ i as u8; 2048]);
            }
        }
        // One create and at most two PCM writes per stem, even at 128.
        assert!(pool.tick <= 3 * count as u64);
        assert!(pool.peak_open <= 64);
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn reopening_an_evicted_pipe_does_not_wait_for_a_reader() {
    let root = crate::test_temp::TempDir::new("hex-stem-pipe");
    let path = root.join("first.wav");
    let mut pool = StemFilePool::new(1, IO_BUFFER_BYTES);
    let slot = pool.create_slot(path.clone()).unwrap();
    pool.create_slot(root.join("second.wav")).unwrap();
    fs::remove_file(&path).unwrap();
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .unwrap()
            .success()
    );
    let (done, result) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        done.send(pool.write_all_slot(slot, b"data").is_err())
            .unwrap()
    });
    assert!(
        result
            .recv_timeout(std::time::Duration::from_secs(1))
            .unwrap()
    );
    worker.join().unwrap();
}

#[test]
fn changed_stem_is_not_written_after_eviction() {
    for replace in [true, false] {
        let root = crate::test_temp::TempDir::new("hex-stem-reopen");
        let mut stage = Staging::new(&root.join("batch")).unwrap();
        let mut pool = StemFilePool::new(1, IO_BUFFER_BYTES);
        let first = stage.path.join("first.wav");
        let second = stage.path.join("next.wav");
        let slot = pool.stage_slot(&mut stage, first.clone(), 4).unwrap();
        pool.write_all_slot(slot, b"data").unwrap();
        pool.stage_slot(&mut stage, second.clone(), 0).unwrap();
        if replace {
            fs::rename(&first, root.join("original.wav")).unwrap();
        }
        let contents: &[u8] = if replace { b"edit" } else { b"x" };
        fs::write(&first, contents).unwrap();
        assert!(pool.write_all_slot(slot, b"next").is_err());
        drop(pool);
        assert!(stage.verify().is_err());
        drop(stage);
        assert!(!second.exists());
        assert_eq!(fs::read(&first).unwrap(), contents);
    }
}

#[test]
fn failed_metadata_during_stage_slot_leaves_zero_orphaned_temp_files() {
    let root = crate::test_temp::TempDir::new("hex-stem-stage-fail");
    let mut stage = Staging::new(&root.join("batch")).unwrap();
    let staging_dir = stage.path.clone();
    let stem_path = staging_dir.join("stem.wav");
    let mut pool = StemFilePool::new(2, IO_BUFFER_BYTES);

    let err = pool
        .stage_slot_with_metadata(&mut stage, stem_path.clone(), 64, |_| {
            Err(io::Error::other("simulated metadata failure"))
        })
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::Other);
    assert!(stem_path.exists());
    // Dropping pool & staging must clean up both the temp file and staging directory.
    drop(pool);
    drop(stage);
    assert!(
        !stem_path.exists(),
        "staged temp file leaked on metadata error"
    );
    assert!(
        !staging_dir.exists(),
        "staging directory leaked on metadata error"
    );
}

#[test]
fn stem_file_pool_caps_open_handles_and_preserves_random_access_seeks() {
    for mode in [
        StemFilePool::new(4, IO_BUFFER_BYTES),
        StemFilePool::for_batch(4, 20, IO_BUFFER_BYTES),
    ] {
        let parent = crate::test_temp::TempDir::new("hex-stems-pool");
        let pool = Rc::new(RefCell::new(mode));
        let mut writers = Vec::new();
        let mut paths = Vec::new();
        for i in 0..20_u8 {
            let path = parent.join(format!("stem-{i:03}.bin"));
            let idx = pool.borrow_mut().create_slot(path.clone()).unwrap();
            let mut writer = PooledStemWriter {
                pool: Rc::clone(&pool),
                index: idx,
            };
            writer.write_all(&[0, 0, 0, 0]).unwrap();
            writers.push(writer);
            paths.push(path);
        }
        for round in 0..3_u8 {
            for (i, writer) in writers.iter_mut().enumerate() {
                writer.write_all(&[i as u8, round]).unwrap();
            }
        }
        for (i, writer) in writers.into_iter().enumerate() {
            let mut w = writer;
            assert_eq!(w.stream_position().unwrap(), 10);
            w.seek(io::SeekFrom::Start(0)).unwrap();
            w.write_all(&(i as u32).to_le_bytes()).unwrap();
            w.sync_and_close().unwrap();
        }
        assert!(pool.borrow().peak_open <= 4);
        assert_eq!(pool.borrow().open_count, 0);
        for (i, path) in paths.iter().enumerate() {
            let bytes = fs::read(path).unwrap();
            let mut expected = (i as u32).to_le_bytes().to_vec();
            for round in 0..3_u8 {
                expected.extend_from_slice(&[i as u8, round]);
            }
            assert_eq!(bytes, expected);
        }
    }
}

#[test]
fn capped_flac_batches_match_uncapped_bytes_including_seek_tables() {
    let root = crate::test_temp::TempDir::new("flac-pool-seek");
    let (revision, stems) = fixture();
    let format = ExportFormat::Flac16;
    for cap in [1, 2] {
        render_stems_with_resources_and_hook(
            StemBatchSpec {
                path: &root.join(cap.to_string()),
                revision: Arc::clone(&revision),
                resources: None,
                start: 0,
                frames: 52_000,
                stems: &stems,
                format,
                control: &ExportControl::default(),
            },
            cap,
            || {},
            None,
            None,
        )
        .unwrap();
    }
    for stem in &stems {
        let name = filename(stem, format);
        assert_eq!(
            fs::read(root.join("1").join(&name)).unwrap(),
            fs::read(root.join("2").join(name)).unwrap()
        );
    }
}

#[test]
fn zero_frame_flac_stem_export_is_refused_before_creating_staging() {
    let parent = crate::test_temp::TempDir::new("hex-stems-empty-flac");
    let (revision, stems) = fixture();
    let error = crate::render_prepared_with_policy(crate::ExportJobSpec {
        path: &parent.join("empty-flac-stems"),
        revision,
        resources: None,
        start: 0,
        frames: 0,
        signal: ExportSignal::Stems(stems.to_vec()),
        format: ExportFormat::Flac16,
        control: &ExportControl::default(),
        publication: &Publication::CreateNew,
    })
    .unwrap_err();
    assert!(matches!(error, ExportError::Invalid(_)));
    assert_eq!(fs::read_dir(&parent).unwrap().count(), 0);
}

#[test]
fn multi_stem_export_above_fd_cap_succeeds_for_wav_and_flac() {
    const { assert!(MAX_OPEN_STEM_FILES <= 64) };
    let parent = crate::test_temp::TempDir::new("hex-stems-fdcap");
    let mut editor = Editor::new(hex_project::Project::new(48_000).unwrap(), 8).unwrap();
    let stem_count = 16;
    let mut stems = Vec::with_capacity(stem_count);
    for i in 0..stem_count {
        let Created::Track(track) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: format!("stem-{i:03}"),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        stems.push(Stem {
            id: OutputCaptureId::Track(track),
            name: format!("stem-{i:03}"),
        });
    }
    let revision = Arc::new(
        PreparedRevision::prepare(
            editor.project(),
            &std::collections::BTreeMap::new(),
            Arc::new(hex_devices::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    for format in [ExportFormat::Pcm16, ExportFormat::Flac16] {
        let batch_path = parent.join(format!("batch-{format:?}"));
        let report = render_stems_with_resources_and_hook(
            StemBatchSpec {
                path: &batch_path,
                revision: Arc::clone(&revision),
                resources: None,
                start: 0,
                frames: 257,
                stems: &stems,
                format,
                control: &ExportControl::default(),
            },
            4,
            || {},
            None,
            None,
        )
        .unwrap();
        assert_eq!(report.frames, 257);
        assert_eq!(fs::read_dir(&batch_path).unwrap().count(), stem_count);
        for stem in [&stems[0], &stems[stem_count - 1]] {
            let stem_path = batch_path.join(filename(stem, format));
            assert!(stem_path.is_file());
            if format.is_flac() {
                let decoded = hex_media::decode_audio_file(
                    &stem_path,
                    hex_media::Limits::new(8 * 1024 * 1024, 65_536),
                )
                .unwrap();
                assert_eq!(decoded.audio().frames().len(), 257);
            }
        }
    }
}

#[test]
fn short_stems_limit_both_open_and_evicted_buffers() {
    for format in [ExportFormat::Pcm16, ExportFormat::Flac24] {
        let frames = 257;
        let limit = writer_limit(format, frames);
        if format.is_flac() {
            assert!((frames * 6..=4096).contains(&(limit as u64)));
        } else {
            assert_eq!(limit as u64, format.header_bytes() + frames * 4);
        }
        for count in [64, 128] {
            let pool = StemFilePool::for_batch(64, count, limit);
            let bytes = pool.writer_capacity() * count
                + pool.pending.iter().map(Vec::capacity).sum::<usize>();
            assert_eq!(bytes, count * limit);
            assert_eq!(
                pool_storage_bound(count, None) - pool_storage_bound(count, Some((format, frames))),
                64 * IO_BUFFER_BYTES - bytes
            );
        }

        assert_eq!(writer_limit(format, u64::MAX), IO_BUFFER_BYTES);
    }
}
