//! Real files in an isolated temp folder; the user's media is never touched.
use super::*;
use crate::service::{Event, Request, Service};
use std::{fs, sync::atomic::AtomicU64};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Files(PathBuf);

impl Files {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "hex-missing-media-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }

    fn wav(&self, relative: &str, rate: u32, frames: u32) -> PathBuf {
        let path = self.0.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut bytes = Vec::from(*b"RIFF");
        bytes.extend_from_slice(&(36 + frames * 2).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&rate.to_le_bytes());
        bytes.extend_from_slice(&(rate * 2).to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&(frames * 2).to_le_bytes());
        for frame in 0..frames {
            bytes.extend_from_slice(&((frame % 64) as i16 * 64).to_le_bytes());
        }
        fs::write(&path, bytes).unwrap();
        path
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Distinct real asset IDs; the type has no public constructor.
fn asset_id(index: u64) -> AssetId {
    let mut editor = hex_project::Editor::new(Project::new(48_000).unwrap(), 1).unwrap();
    let mut last = None;
    for _ in 0..index {
        let hex_project::Created::Asset(id) = editor
            .execute(hex_project::Command::from(
                hex_project::ClipCommand::AddAsset {
                    path: "x.wav".into(),
                    sample_rate: 48_000,
                    frames: 1,
                },
            ))
            .unwrap()
        else {
            panic!("asset")
        };
        last = Some(id);
    }
    last.unwrap()
}

fn item(id: u64, path: PathBuf, frames: u64) -> MissingMedia {
    MissingMedia {
        asset: asset_id(id),
        expected_path: path,
        project_relative_path: None,
        source_fingerprint: None,
        source_frames: frames,
        source_sample_rate: 48_000,
        device_original: false,
        usages: Vec::new(),
        usage_count: 0,
    }
}

fn search(missing: &[MissingMedia], roots: &[PathBuf], limits: SearchLimits) -> SearchOutcome {
    search_folders(
        missing,
        roots,
        limits,
        &AtomicBool::new(false),
        &AtomicUsize::new(0),
    )
}

#[test]
fn candidate_fit_flags_rate_and_length_mismatches() {
    let files = Files::new();
    let expected = item(1, files.0.join("old/kick.wav"), 100);
    let good = files.wav("new/kick.wav", 48_000, 100);
    let short = files.wav("short/kick.wav", 48_000, 99);
    let rate = files.wav("rate/kick.wav", 44_100, 100);
    assert_eq!(check_candidate(&expected, &good), CandidateFit::Matches);
    assert!(
        matches!(check_candidate(&expected, &short), CandidateFit::Mismatch(m) if m.contains("length"))
    );
    assert!(
        matches!(check_candidate(&expected, &rate), CandidateFit::Mismatch(m) if m.contains("rate"))
    );
    assert!(!check_candidate(&expected, &files.0.join("none.wav")).usable());
    let rebound = candidate_header_error(hex_media::ImportError::SourceChanged);
    assert!(
        !rebound.usable(),
        "a changed candidate must be inspected again"
    );
    fs::write(files.0.join("text.wav"), b"not audio").unwrap();
    let unverified = check_candidate(&expected, &files.0.join("text.wav"));
    assert!(matches!(unverified, CandidateFit::Unverified(_)));
}

#[test]
fn folder_search_matches_compressed_wave_duration_without_block_padding() {
    let files = Files::new();
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../hex-media/tests/fixtures");
    let mut missing = Vec::new();
    for (index, name) in ["adpcm_ima_wav-1.wav", "adpcm_ms-2.wav"]
        .into_iter()
        .enumerate()
    {
        let path = files.0.join(name);
        fs::copy(fixtures.join(name), &path).unwrap();
        let original = item(index as u64 + 1, Path::new("/gone").join(name), 2_200);
        let mut wrong = original.clone();
        wrong.source_frames += 1;
        assert!(
            matches!(check_candidate(&wrong,&path), CandidateFit::Mismatch(reason) if reason.contains("length"))
        );
        wrong.source_sample_rate = 44_100;
        assert!(
            matches!(check_candidate(&wrong,&path), CandidateFit::Mismatch(reason) if reason.contains("rate"))
        );
        missing.push(original);
    }
    let outcome = search(
        &missing,
        std::slice::from_ref(&files.0),
        SearchLimits::default(),
    );
    for item in &missing {
        let expected = files.0.join(item.expected_path.file_name().unwrap());
        assert_eq!(outcome.unique_match(item.asset), Some(expected.as_path()));
    }
}

#[cfg(unix)]
#[test]
fn candidate_access_tracks_real_read_permission_changes() {
    use std::os::unix::fs::PermissionsExt;

    let files = Files::new();
    let expected = item(1, files.0.join("old/kick.wav"), 10);
    let path = files.wav("moved/kick.wav", 48_000, 10);
    let proposals = BTreeMap::from([(expected.asset, vec![path.clone()])]);
    let catalog = || {
        check_candidate_lists(
            std::slice::from_ref(&expected),
            &proposals,
            1,
            &AtomicBool::new(false),
        )
    };
    let permissions = fs::metadata(&path).unwrap().permissions();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    // Privileged test users may still read mode-zero files.
    match fs::File::open(&path) {
        Err(error) => {
            assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied);
            let fit = check_candidate(&expected, &path);
            assert!(matches!(fit, CandidateFit::Unusable(_)), "{fit:?}");
            let outcome = catalog();
            assert_eq!(outcome.unreadable, 1);
            assert!(outcome.unique_match(expected.asset).is_none());
        }
        Ok(_) => assert_eq!(check_candidate(&expected, &path), CandidateFit::Matches),
    }
    fs::set_permissions(&path, permissions).unwrap();
    assert_eq!(check_candidate(&expected, &path), CandidateFit::Matches);
    assert_eq!(catalog().unique_match(expected.asset), Some(path.as_path()));
}

#[test]
fn relative_resolve_maps_siblings_under_a_moved_root() {
    let files = Files::new();
    let old = files.0.join("old-library");
    let missing = vec![
        item(1, old.join("drums/kick.wav"), 10),
        item(2, old.join("drums/snare.wav"), 20),
        item(3, old.join("keys/pad.wav"), 30),
        item(4, old.join("keys/wrong.wav"), 40),
        item(5, files.0.join("elsewhere/hat.wav"), 50),
    ];
    let picked = files.wav("library/drums/kick.wav", 48_000, 10);
    files.wav("library/drums/snare.wav", 48_000, 20);
    files.wav("library/keys/pad.wav", 48_000, 30);
    files.wav("library/keys/wrong.wav", 48_000, 41);
    files.wav("library/hat.wav", 48_000, 50);
    let resolve = |cancelled: &mut dyn FnMut() -> bool| {
        resolve_relative(&missing, &BTreeMap::new(), &missing[0], &picked, cancelled)
    };
    assert!(
        resolve(&mut || true).is_empty(),
        "retired locate still searched siblings"
    );
    let mut polls = 0;
    let partial = resolve(&mut || {
        polls += 1;
        polls > 2 // Stop after the chosen row and its first sibling.
    });
    let mapped = resolve(&mut || false);
    assert_eq!(partial, mapped[..1]);
    assert_eq!(
        mapped,
        vec![
            (missing[1].asset, files.0.join("library/drums/snare.wav")),
            (missing[2].asset, files.0.join("library/keys/pad.wav")),
        ]
    );
    let already = BTreeMap::from([(missing[1].asset, PathBuf::from("/chosen"))]);
    let renamed = files.wav("renamed/kick-v2.wav", 48_000, 10);
    files.wav("renamed/snare.wav", 48_000, 20);
    assert!(resolve_relative(&missing, &already, &missing[0], &renamed, || false).is_empty());

    // The old folder can return while the panel still shows the original report.
    let restored = files.wav("old-library/drums/kick.wav", 48_000, 10);
    let sibling = files.wav("old-library/drums/snare.wav", 48_000, 20);
    files.wav("old-library/keys/pad.wav", 48_000, 30);
    assert_eq!(
        resolve_relative(&missing, &BTreeMap::new(), &missing[0], &restored, || false),
        [(missing[1].asset, sibling)],
        "locating the restored WAV must recheck its own folder"
    );
}

#[test]
fn shared_candidate_names_preserve_each_assets_expected_rate_and_length() {
    let files = Files::new();
    let wave = files.wav("a/snare.wav", 48000, 10);
    let damaged = files.0.join("b/snare.wav");
    fs::create_dir(damaged.parent().unwrap()).unwrap();
    fs::write(&damaged, b"broken header").unwrap();
    let mut missing = [
        item(1, "/one/snare.wav".into(), 10),
        item(2, "/two/SNARE.WAV".into(), 11),
        item(3, "/three/snare.wav".into(), 10),
    ];
    missing[2].source_sample_rate = 44100;
    let outcome = search(
        &missing,
        std::slice::from_ref(&files.0),
        SearchLimits::default(),
    );
    assert_eq!(outcome.unique_match(missing[0].asset), Some(wave.as_path()));
    let expected = [
        CandidateFit::Matches,
        CandidateFit::Mismatch("length 10 frames, expected 11 frames".into()),
        CandidateFit::Mismatch("sample rate 48000 hz, expected 44100 hz".into()),
    ];
    for (item, expected) in missing.iter().zip(expected) {
        let fits = &outcome.candidates[&item.asset];
        assert_eq!(fits.len(), 2);
        assert!(fits.contains(&(wave.clone(), expected)));
        assert!(
            fits.iter()
                .any(|(path, fit)| path == &damaged && matches!(fit, CandidateFit::Unverified(_)))
        );
    }
    assert!(outcome.unique_match(missing[1].asset).is_none());
    assert!(outcome.unique_match(missing[2].asset).is_none());
}

#[test]
fn one_historical_track_zero_cannot_automatically_relink_two_distinct_bounces() {
    let files = Files::new();
    let candidate = files.wav("found/track-0.wav", 48_000, 10);
    let missing = [
        item(1, "/old/arrangement-123/track-0.wav".into(), 10),
        item(2, "/old/arrangement-456/track-0.wav".into(), 10),
    ];
    let report = search(&missing, &[files.0.join("found")], SearchLimits::default());
    for row in missing {
        assert_eq!(report.unique_match(row.asset), None);
        assert_eq!(
            report.candidates[&row.asset],
            [(candidate.clone(), CandidateFit::Matches)]
        );
    }
}

#[test]
fn folder_search_checks_fingerprints_when_both_the_path_and_name_changed() {
    let files = Files::new();
    let original = files.wav("gone/track-0.wav", 48_000, 10);
    let renamed = files.0.join("found/renamed.wav");
    let wrong = files.wav("found/track-0.wav", 48_000, 10);
    let mut bytes = fs::read(&wrong).unwrap();
    bytes[44] ^= 0x80;
    fs::write(&wrong, bytes).unwrap();
    let mut missing = item(1, original.clone(), 10);
    missing.source_fingerprint =
        Some(hex_media::source_file_fingerprint(&original, 64, || false).unwrap());
    fs::rename(&original, &renamed).unwrap();
    let report = search(
        std::slice::from_ref(&missing),
        &[files.0.join("found")],
        SearchLimits::default(),
    );
    assert_eq!(report.unique_match(missing.asset), Some(renamed.as_path()));
    assert!(matches!(
        check_candidate(&missing, &wrong),
        CandidateFit::Mismatch(_)
    ));
    assert!(matches!(
        check_candidate(&missing, &renamed),
        CandidateFit::Matches
    ));

    let mut editor = hex_project::Editor::new(Project::new(48_000).unwrap(), 1).unwrap();
    let hex_project::Created::Asset(asset) = editor
        .execute(
            hex_project::ClipCommand::AddAsset {
                path: original,
                sample_rate: 48_000,
                frames: 10,
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("asset")
    };
    let project = editor
        .project()
        .clone()
        .with_asset_fingerprints([(asset, missing.source_fingerprint.unwrap())])
        .unwrap();
    let saved = project.asset(asset).unwrap();
    verify_relink_fingerprint(saved, &renamed, || false).unwrap();
    fs::copy(&wrong, &renamed).unwrap();
    assert!(verify_relink_fingerprint(saved, &renamed, || false).is_err());
}

#[test]
fn locate_project_folder_matches_nested_bounces_with_equal_audio_dimensions() {
    let files = Files::new();
    let first = "samples/bounces/arrangement-123/track-0.wav";
    let second = "samples/bounces/arrangement-456/track-0.wav";
    let mut editor = hex_project::Editor::new(Project::new(48_000).unwrap(), 1).unwrap();
    let original_base = files.0.join("Old Song");
    let missing_base = files.0.join("Moved Document");
    for path in [
        PathBuf::from(first),
        original_base.join(second),
        files.0.join("Library/track-0.wav"),
    ] {
        editor
            .execute(
                hex_project::ClipCommand::AddAsset {
                    path,
                    sample_rate: 48_000,
                    frames: 10,
                }
                .into(),
            )
            .unwrap();
    }
    let report = report_for(editor.project(), &missing_base).unwrap();
    assert_eq!(report.len(), 3);
    let renamed_root = files.0.join("Renamed Song");
    let candidates =
        [first, second].map(|path| files.wav(&format!("Renamed Song/{path}"), 48_000, 10));
    let cancel = AtomicBool::new(false);
    let progress = AtomicUsize::new(0);
    let by_name = search(
        &report,
        std::slice::from_ref(&renamed_root),
        SearchLimits::default(),
    );
    assert!(by_name.unique_match(report[0].asset).is_none());
    assert!(by_name.unique_match(report[1].asset).is_none());
    let by_path = locate_project_folder(&report, &renamed_root, &cancel, &progress);
    for (row, path) in report.iter().zip(&candidates) {
        assert_eq!(by_path.unique_match(row.asset), Some(path.as_path()));
    }
    assert!(by_path.unique_match(report[2].asset).is_none());
    assert_eq!(progress.load(Ordering::Relaxed), 2);
}

#[test]
fn folder_search_reports_unique_ambiguous_and_mismatched_candidates() {
    let files = Files::new();
    let missing = vec![
        item(1, PathBuf::from("/gone/Kick.wav"), 10),
        item(2, PathBuf::from("/gone/snare.wav"), 20),
        item(3, PathBuf::from("/gone/pad.wav"), 30),
        item(4, PathBuf::from("/gone/absent.wav"), 40),
    ];
    let kick = files.wav("a/deep/KICK.WAV", 48_000, 10);
    files.wav("a/snare.wav", 48_000, 20);
    files.wav("b/snare.wav", 48_000, 20);
    files.wav("b/pad.wav", 48_000, 31);
    let outcome = search(
        &missing,
        std::slice::from_ref(&files.0),
        SearchLimits::default(),
    );
    assert_eq!(outcome.stopped, None);
    assert_eq!(outcome.unique_match(missing[0].asset), Some(kick.as_path()));
    assert_eq!(outcome.candidates[&missing[1].asset].len(), 2);
    assert_eq!(outcome.unique_match(missing[1].asset), None);
    assert!(matches!(
        outcome.candidates[&missing[2].asset][0].1,
        CandidateFit::Mismatch(_)
    ));
    assert_eq!(outcome.unique_match(missing[2].asset), None);
    assert!(!outcome.candidates.contains_key(&missing[3].asset));
}

#[cfg(unix)]
#[test]
fn relink_matching_keeps_distinct_native_filenames_separate() {
    use std::{ffi::OsString, os::unix::ffi::OsStringExt};
    let files = Files::new();
    let shown = files.wav("k�ck.wav", 48000, 10);
    let native = OsString::from_vec(vec![b'k', 0xff, b'c', b'k', b'.', b'w', b'a', b'v']);
    let missing = item(1, PathBuf::from("old").join(native), 10);
    let catalog = check_candidate_lists(
        std::slice::from_ref(&missing),
        &BTreeMap::from([(missing.asset, vec![shown])]),
        8,
        &AtomicBool::new(false),
    );
    let folder = search(
        std::slice::from_ref(&missing),
        std::slice::from_ref(&files.0),
        SearchLimits::default(),
    );
    for result in [catalog, folder] {
        assert!(
            result.candidates.is_empty(),
            "distinct native filenames were treated as the same sample"
        );
    }
}

#[test]
fn proposed_candidate_lists_resolve_exact_ambiguous_mismatched_and_none() {
    let files = Files::new();
    let missing = vec![
        item(1, PathBuf::from("/gone/Kick.wav"), 10),
        item(2, PathBuf::from("/gone/snare.wav"), 20),
        item(3, PathBuf::from("/gone/pad.wav"), 30),
        item(4, PathBuf::from("/gone/absent.wav"), 40),
    ];
    let kick = files.wav("a/KICK.WAV", 48_000, 10);
    let snares = [
        files.wav("a/snare.wav", 48_000, 20),
        files.wav("b/snare.wav", 48_000, 20),
    ];
    let pad = files.wav("b/pad.wav", 44_100, 30);
    let renamed = files.wav("b/other.wav", 48_000, 10);
    let lists = BTreeMap::from([
        // A differently named catalog proposal is not this matcher's business.
        (missing[0].asset, vec![renamed, kick.clone(), kick.clone()]),
        (
            missing[1].asset,
            vec![snares[0].clone(), snares[0].clone(), snares[1].clone()],
        ),
        (missing[2].asset, vec![pad]),
        (missing[3].asset, vec![files.0.join("gone/absent.wav")]),
    ]);
    let cancel = AtomicBool::new(false);
    let outcome = check_candidate_lists(&missing, &lists, 8, &cancel);
    assert_eq!(outcome.stopped, None);
    assert_eq!(outcome.scanned, 5);
    assert_eq!(outcome.unique_match(missing[0].asset), Some(kick.as_path()));
    assert_eq!(outcome.candidates[&missing[0].asset].len(), 1);
    assert_eq!(outcome.unique_match(missing[1].asset), None);
    assert_eq!(outcome.candidates[&missing[1].asset].len(), 2);
    assert!(matches!(
        outcome.candidates[&missing[2].asset][0].1,
        CandidateFit::Mismatch(_)
    ));
    assert!(matches!(
        outcome.candidates[&missing[3].asset][0].1,
        CandidateFit::Unusable(_)
    ));
    assert_eq!(outcome.unreadable, 1);

    let capped = check_candidate_lists(&missing[1..2], &lists, 1, &cancel);
    assert_eq!(capped.candidates[&missing[1].asset].len(), 1);
    cancel.store(true, Ordering::Relaxed);
    let unrelated = BTreeMap::from([(missing[0].asset, vec![PathBuf::from("other.wav")])]);
    for proposals in [&unrelated, &BTreeMap::new()] {
        let abandoned = check_candidate_lists(&missing, proposals, 8, &cancel);
        assert_eq!(
            abandoned.stopped,
            Some(SearchStop::Cancelled),
            "cancelled lookup reported completion"
        );
        assert_eq!(abandoned.scanned, 0);
    }
    let stopped = check_candidate_lists(&missing, &lists, 8, &cancel);
    assert_eq!(stopped.stopped, Some(SearchStop::Cancelled));
    assert!(stopped.candidates.is_empty());
}

#[test]
fn shared_catalog_proposal_rechecks_each_asset_and_refreshes_on_next_lookup() {
    let files = Files::new();
    let candidate = files.0.join("found/snare.wav");
    let missing = [
        item(1, PathBuf::from("a/snare.wav"), 20),
        item(2, PathBuf::from("b/snare.wav"), 40),
    ];
    let lists = missing
        .iter()
        .map(|item| (item.asset, vec![candidate.clone()]))
        .collect();
    let lookup = || check_candidate_lists(&missing, &lists, 1, &AtomicBool::new(false));
    for (frames, matched, mismatched) in [(20, 0, 1), (40, 1, 0)] {
        files.wav("found/snare.wav", 48_000, frames);
        let outcome = lookup();
        assert_eq!((outcome.scanned, outcome.unreadable), (2, 0));
        assert_eq!(
            outcome.unique_match(missing[matched].asset),
            Some(candidate.as_path())
        );
        assert!(matches!(
            outcome.candidates[&missing[mismatched].asset][0].1,
            CandidateFit::Mismatch(_)
        ));
    }
    fs::remove_file(candidate).unwrap();
    let unavailable = lookup();
    assert_eq!((unavailable.scanned, unavailable.unreadable), (2, 2));
}

#[test]
fn truncated_media_candidates_are_choices_even_when_one_match_is_visible() {
    let files = Files::new();
    let snare = item(1, PathBuf::from("old/snare.wav"), 20);
    let kick = item(2, PathBuf::from("old/kick.wav"), 10);
    let a = files.wav("a/snare.wav", 48000, 20);
    let b = files.wav("b/snare.wav", 48000, 20);
    let c = files.wav("c/kick.wav", 48000, 10);
    let ids = (snare.asset, kick.asset);
    let missing = [snare, kick];
    let lists = BTreeMap::from([
        (ids.0, vec![a.clone(), a, b]),
        (ids.1, vec![c.clone(), c.clone()]),
    ]);
    let catalog = check_candidate_lists(&missing, &lists, 1, &AtomicBool::new(false));
    let folder = search(
        &missing,
        std::slice::from_ref(&files.0),
        SearchLimits {
            max_candidates: 1,
            ..Default::default()
        },
    );
    for outcome in [catalog, folder] {
        assert_eq!(outcome.candidates[&ids.0].len(), 1);
        assert!(
            outcome.unique_match(ids.0).is_none(),
            "capped search selected an ambiguous sample"
        );
        assert_eq!(outcome.unique_match(ids.1), Some(c.as_path()));
    }
}

#[test]
fn folder_search_finishes_without_io_when_no_names_remain() {
    let files = Files::new();
    files.wav("a/kick.wav", 48_000, 10);
    let absent = files.0.join("missing");
    let roots = [files.0.clone(), absent];
    for missing in [Vec::new(), vec![item(1, PathBuf::new(), 10)]] {
        let outcome = search(&missing, &roots, SearchLimits::default());
        assert_eq!(
            (outcome.scanned, outcome.unreadable, outcome.stopped),
            (0, 0, None),
            "empty relink request traversed the filesystem"
        );
    }
    let cancel = AtomicBool::new(true);
    let progress = AtomicUsize::new(0);
    let stopped = search_folders(&[], &roots, SearchLimits::default(), &cancel, &progress);
    assert_eq!(stopped.stopped, Some(SearchStop::Cancelled));
    assert_eq!(progress.load(Ordering::Relaxed), 0);
}

#[test]
fn overlapping_search_roots_use_the_shallowest_depth_for_each_directory() {
    let files = Files::new();
    let outer = files.0.join("library");
    let inner = outer.join("drums");
    let sample = files.wav("library/drums/kit/kick.wav", 48_000, 10);
    let missing = [item(1, PathBuf::from("old/kick.wav"), 10)];
    for roots in [
        [outer.clone(), inner.clone()],
        [inner.clone(), outer.clone()],
    ] {
        let outcome = search(
            &missing,
            &roots,
            SearchLimits {
                max_depth: 1,
                ..Default::default()
            },
        );
        assert_eq!(
            outcome.unique_match(missing[0].asset),
            Some(sample.as_path())
        );
        assert_eq!(outcome.scanned, 3, "each directory should be read once");
        assert_eq!(outcome.depth_skipped, 0);
    }
    let explicit = search(
        &missing,
        &[outer.clone(), inner.clone(), inner.join("kit")],
        SearchLimits {
            max_depth: 0,
            ..Default::default()
        },
    );
    assert_eq!(explicit.depth_skipped, 0);
    assert_eq!(
        explicit.unique_match(missing[0].asset),
        Some(sample.as_path())
    );
    let partial = search(
        &missing,
        &[outer],
        SearchLimits {
            max_depth: 1,
            ..Default::default()
        },
    );
    assert_eq!(partial.depth_skipped, 1);
    assert!(partial.candidates.is_empty());
}

#[test]
fn unfinished_folder_search_keeps_a_match_pending_when_another_is_unvisited() {
    let files = Files::new();
    let first = files.wav("first/kick.wav", 48000, 10);
    files.wav("other/deeper/kick.wav", 48000, 10);
    let roots = [files.0.join("first"), files.0.join("other")];
    let missing = [item(1, PathBuf::from("old/kick.wav"), 10)];
    let asset = missing[0].asset;
    for limits in [
        SearchLimits {
            max_entries: 1,
            ..SearchLimits::default()
        },
        SearchLimits {
            max_depth: 0,
            ..SearchLimits::default()
        },
    ] {
        let partial = search(&missing, &roots, limits);
        assert!(partial.stopped == Some(SearchStop::EntryLimit) || partial.depth_skipped == 1);
        assert_eq!(
            partial.candidates[&asset],
            [(first.clone(), CandidateFit::Matches)]
        );
        assert!(
            partial.unique_match(asset).is_none(),
            "partial search resolved the first WAV"
        );
    }
    let complete = search(&missing, &roots, SearchLimits::default());
    assert_eq!(complete.candidates[&asset].len(), 2);
    assert!(complete.unique_match(asset).is_none());
    let single = search(&missing, &roots[..1], SearchLimits::default());
    assert_eq!(single.unique_match(asset), Some(first.as_path()));
}

#[test]
fn folder_search_is_bounded_and_cancellable() {
    let files = Files::new();
    let missing = vec![item(1, PathBuf::from("/gone/kick.wav"), 10)];
    files.wav("1/2/3/kick.wav", 48_000, 10);
    for i in 0..5 {
        files.wav(&format!("flat/{i}.wav"), 48_000, 1);
    }
    let shallow = search(
        &missing,
        std::slice::from_ref(&files.0),
        SearchLimits {
            max_depth: 2,
            ..SearchLimits::default()
        },
    );
    assert!(shallow.candidates.is_empty());
    assert_eq!(shallow.depth_skipped, 1);
    let capped = search(
        &missing,
        &[files.0.join("flat")],
        SearchLimits {
            max_entries: 3,
            ..SearchLimits::default()
        },
    );
    assert_eq!(
        (capped.scanned, capped.stopped),
        (3, Some(SearchStop::EntryLimit))
    );
    let progress = AtomicUsize::new(0);
    let cancelled = search_folders(
        &missing,
        std::slice::from_ref(&files.0),
        SearchLimits::default(),
        &AtomicBool::new(true),
        &progress,
    );
    assert_eq!(cancelled.stopped, Some(SearchStop::Cancelled));
    assert_eq!(progress.load(Ordering::Relaxed), 0);
    let unreadable = search(
        &missing,
        &[files.0.join("no-such-root")],
        SearchLimits::default(),
    );
    assert_eq!((unreadable.unreadable, unreadable.stopped), (1, None));
}

#[cfg(unix)]
#[test]
fn folder_search_follows_a_linked_file_and_counts_broken_links() {
    let files = Files::new();
    let sample = files.wav("actual/sample.wav", 48000, 10);
    let links = files.0.join("links");
    fs::create_dir(&links).unwrap();
    let hit = links.join("kick.wav");
    std::os::unix::fs::symlink(&sample, &hit).unwrap();
    std::os::unix::fs::symlink(links.join("absent"), links.join("broken.wav")).unwrap();
    let missing = item(1, PathBuf::from("missing/KICK.WAV"), 10);
    let result = search(
        std::slice::from_ref(&missing),
        &[links],
        SearchLimits::default(),
    );
    assert_eq!(result.unique_match(missing.asset), Some(hit.as_path()));
    assert_eq!((result.scanned, result.unreadable), (2, 1));
}

#[cfg(unix)]
#[test]
fn folder_search_survives_symlink_cycles() {
    let files = Files::new();
    let missing = vec![item(1, PathBuf::from("/gone/kick.wav"), 10)];
    files.wav("lib/kick.wav", 48_000, 10);
    std::os::unix::fs::symlink(files.0.join("lib"), files.0.join("lib/loop")).unwrap();
    std::os::unix::fs::symlink(files.0.join("lib"), files.0.join("alias")).unwrap();
    for max_depth in [1, 32] {
        let outcome = search(
            &missing,
            std::slice::from_ref(&files.0),
            SearchLimits {
                max_depth,
                ..Default::default()
            },
        );
        assert_eq!(outcome.stopped, None);
        // "alias" sorts first, so the shared directory is visited once through it.
        let found = outcome.unique_match(missing[0].asset).unwrap();
        assert_eq!(found, files.0.join("alias/kick.wav"));
    }
}

fn next(service: &Service) -> Event {
    service
        .events
        .recv_timeout(crate::test_wait::HANG_BOUND)
        .unwrap()
}

fn run(service: &Service, request: Request) -> Event {
    service.submit(request).unwrap();
    let event = next(service);
    assert!(event.error.is_none(), "{:?}", event.error);
    event
}

#[test]
fn moved_media_is_reported_found_and_relinked_on_open_then_saved() {
    let files = Files::new();
    let original = files.wav("old/drums/kick.wav", 48_000, 256);
    let service = Service::new(48_000, 16, 1 << 20).unwrap();
    let _ = next(&service);
    let imported = run(&service, Request::Import(original.clone()));
    let asset = imported.state.project.assets().next().unwrap().id();
    let saved = files.0.join("song.hex");
    run(&service, Request::SaveNew(saved.clone()));
    let saved_bytes = fs::read(&saved).unwrap();

    let moved = files.0.join("new/drums/kick.wav");
    fs::create_dir_all(moved.parent().unwrap()).unwrap();
    fs::rename(&original, &moved).unwrap();
    let media_bytes = fs::read(&moved).unwrap();

    let source = ProjectSource::Saved(saved.clone());
    let report = missing_media_report(&source).unwrap();
    assert_eq!(report.len(), 1);
    assert_eq!(
        (report[0].asset, &report[0].expected_path),
        (asset, &original)
    );
    assert_eq!(report[0].usage_count, 1);
    assert!(matches!(
        &report[0].usages[0],
        MediaUsage::ArrangementClip { .. }
    ));

    // Opening without a relink keeps the asset offline instead of failing.
    let offline = run(&service, Request::Open(saved.clone()));
    assert!(offline.project_replaced && offline.error.is_none());
    assert!(offline.state.project.asset_offline(asset));
    assert_eq!(offline.state.project.asset(asset).unwrap().path(), original);

    let outcome = search(&report, &[files.0.join("new")], SearchLimits::default());
    let found = outcome.unique_match(asset).unwrap().to_path_buf();
    assert_eq!(found, moved);
    let hidden = files.0.join("temporarily-away.wav");
    fs::rename(&found, &hidden).unwrap();
    service
        .submit(Request::OpenWith {
            source: source.clone(),
            relinks: BTreeMap::from([(asset, found.clone())]),
        })
        .unwrap();
    let refused = next(&service);
    let reason = refused
        .error
        .as_deref()
        .expect("open accepted a vanished replacement");
    assert!(reason.contains("located media is missing"), "{reason}");
    assert!(
        reason.contains(&hex_storage::text::verbatim(found.display())),
        "{reason}"
    );
    assert!(!refused.project_replaced);
    assert_eq!(refused.state.project, offline.state.project);
    assert_eq!(fs::read(&saved).unwrap(), saved_bytes);
    fs::rename(hidden, &found).unwrap();
    let opened = run(
        &service,
        Request::OpenWith {
            source,
            relinks: BTreeMap::from([(asset, found)]),
        },
    );
    assert!(opened.project_replaced && opened.state.unsaved);
    assert_eq!(opened.state.project.asset(asset).unwrap().path(), moved);
    // Opening and relinking stay in memory until a deliberate save.
    assert_eq!(fs::read(&saved).unwrap(), saved_bytes);

    run(&service, Request::SaveCurrent);
    assert!(
        missing_media_report(&ProjectSource::Saved(saved.clone()))
            .unwrap()
            .is_empty()
    );
    let reopened = run(&service, Request::Open(saved));
    assert_eq!(reopened.state.project.asset(asset).unwrap().path(), moved);
    assert_eq!(fs::read(&moved).unwrap(), media_bytes);
}

#[test]
fn missing_media_opens_offline_keeps_clips_and_saves_original_paths() {
    let files = Files::new();
    let kick = files.wav("old/kick.wav", 48_000, 256);
    let snare = files.wav("online/snare.wav", 48_000, 128);
    let service = Service::new(48_000, 16, 1 << 20).unwrap();
    let _ = next(&service);
    run(&service, Request::Import(kick.clone()));
    let imported = run(&service, Request::Import(snare.clone()));
    let id_of = |project: &Project, path: &Path| {
        project
            .assets()
            .find(|asset| asset.path() == path)
            .unwrap()
            .id()
    };
    let kick_id = id_of(&imported.state.project, &kick);
    let snare_id = id_of(&imported.state.project, &snare);
    let clips = |project: &Project| {
        project
            .tracks()
            .iter()
            .flat_map(|track| track.clips())
            .count()
    };
    let clip_count = clips(&imported.state.project);
    assert_eq!(clip_count, 2);
    let saved = files.0.join("song.hex");
    run(&service, Request::SaveNew(saved.clone()));
    fs::remove_file(&kick).unwrap();

    let opened = run(&service, Request::Open(saved.clone()));
    assert!(opened.error.is_none(), "{:?}", opened.error);
    assert!(opened.project_replaced);
    let project = &opened.state.project;
    assert_eq!(project.offline_assets().collect::<Vec<_>>(), [kick_id]);
    assert!(!project.asset_offline(snare_id));
    assert_eq!(clips(project), clip_count, "offline clips are kept");
    assert_eq!(project.asset(kick_id).unwrap().path(), kick);

    // Saving keeps the original path; reopening still finds it missing.
    run(&service, Request::SaveCurrent);
    let parent = kick.parent().unwrap();
    fs::remove_dir(parent).unwrap();
    fs::write(parent, b"unrelated file").unwrap();
    let report = missing_media_report(&ProjectSource::Saved(saved.clone())).unwrap();
    assert_eq!(report.len(), 1);
    assert_eq!(report[0].expected_path, kick);
    let reopened = run(&service, Request::Open(saved));
    assert!(reopened.state.project.asset_offline(kick_id));
    assert_eq!(clips(&reopened.state.project), clip_count);
    assert!(!reopened.state.project.asset_offline(snare_id));
    assert_eq!(fs::read(parent).unwrap(), b"unrelated file");
    assert!(!kick.exists(), "opening never recreates missing media");
}

#[test]
fn offline_media_relinks_in_place_as_one_undo_step_and_saves_new_paths() {
    let files = Files::new();
    let kick = files.wav("old/kick.wav", 48_000, 256);
    let service = Service::new(48_000, 16, 256).unwrap();
    let _ = next(&service);
    let imported = run(&service, Request::Import(kick.clone()));
    let asset = imported.state.project.assets().next().unwrap().id();
    let saved = files.0.join("song.hex");
    run(&service, Request::SaveNew(saved.clone()));
    let moved = files.0.join("new/kick.wav");
    fs::create_dir_all(moved.parent().unwrap()).unwrap();
    fs::rename(&kick, &moved).unwrap();
    let wrong = files.wav("new/short.wav", 48_000, 100);

    let opened = run(&service, Request::Open(saved.clone()));
    assert!(opened.state.project.asset_offline(asset));
    let offline_project = opened.state.project.clone();

    // A file whose length differs is refused and changes nothing.
    service
        .submit(Request::RelinkMedia(BTreeMap::from([(asset, wrong)])))
        .unwrap();
    let refused = next(&service);
    assert!(
        refused
            .error
            .as_deref()
            .is_some_and(|e| e.contains("rate or frame count")),
        "{:?}",
        refused.error
    );
    assert_eq!(refused.state.project, offline_project);

    let relinked = run(
        &service,
        Request::RelinkMedia(BTreeMap::from([(asset, moved.clone())])),
    );
    assert!(relinked.state.unsaved);
    assert!(!relinked.state.project.asset_offline(asset));
    assert_eq!(relinked.state.project.asset(asset).unwrap().path(), moved);

    let undone = run(&service, Request::Undo);
    assert!(undone.state.project.asset_offline(asset));
    assert_eq!(undone.state.project.asset(asset).unwrap().path(), kick);
    let redone = run(&service, Request::Redo);
    assert!(!redone.state.project.asset_offline(asset));
    assert_eq!(redone.state.project.asset(asset).unwrap().path(), moved);

    // Undo keeps the old resident PCM for Redo. A subsequent relink replaces
    // this allocation and must still fit a one-asset session.
    run(&service, Request::Undo);
    let alternative = files.wav("another/kick.wav", 48_000, 256);
    let replaced = run(
        &service,
        Request::RelinkMedia(BTreeMap::from([(asset, alternative.clone())])),
    );
    assert_eq!(
        replaced.state.project.asset(asset).unwrap().path(),
        alternative
    );

    run(&service, Request::SaveCurrent);
    assert!(
        missing_media_report(&ProjectSource::Saved(saved.clone()))
            .unwrap()
            .is_empty()
    );
    let reopened = run(&service, Request::Open(saved));
    assert!(!reopened.state.project.asset_offline(asset));
    assert_eq!(
        reopened.state.project.asset(asset).unwrap().path(),
        alternative
    );
}

#[test]
fn offline_report_counts_all_arrangement_uses_and_keeps_the_first_names() {
    use hex_project::{Command, Created, Editor};
    let mut editor = Editor::new(Project::new(48000).unwrap(), 1).unwrap();
    let Created::Imported { asset, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "Kit".into(),
            path: "kit.wav".into(),
            sample_rate: 48000,
            frames: 1,
        }))
        .unwrap()
    else {
        panic!("import");
    };
    let mut snapshot = editor.project().snapshot();
    let clips = snapshot.tracks[0].audio_clips_mut().unwrap();
    let mut clip = clips[0].clone();
    for i in 1..=MAX_USAGES {
        clip.id = snapshot.next_id;
        snapshot.next_id += 1;
        clip.start = i as u64;
        clip.name = format!("take {i}");
        clips.push(clip.clone());
    }
    let project = Project::from_snapshot(snapshot)
        .unwrap()
        .with_offline_assets([asset])
        .unwrap();
    let report = offline_media_report(&project, None);
    let [item] = report.as_slice() else {
        panic!("one missing file");
    };
    assert_eq!(item.usage_count, MAX_USAGES + 1);
    let track = &project.tracks()[0];
    let expected: Vec<_> = track
        .clips()
        .iter()
        .take(MAX_USAGES)
        .map(|clip| MediaUsage::ArrangementClip {
            track: track.name().into(),
            clip: clip.name().into(),
        })
        .collect();
    assert_eq!(item.usages, expected);
}

#[test]
fn offline_media_report_attributes_assets_inside_nested_grouped_clips() {
    use hex_project::{Command, Created, Editor};
    let mut editor = Editor::new(Project::new(48000).unwrap(), 16).unwrap();
    let mut import = |name: &str| {
        let Created::Imported { track, clip, asset } = editor
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: name.into(),
                path: format!("{name}.wav").into(),
                sample_rate: 48000,
                frames: 128,
            }))
            .unwrap()
        else {
            panic!("import");
        };
        (track, clip, asset)
    };
    let (track, first, anchor) = import("drums");
    let (_, second, child) = import("claps");
    editor
        .execute(Command::from(hex_project::ClipCommand::MoveClip {
            clip: second,
            track,
            start: 128,
        }))
        .unwrap();
    let Created::Clip(inner) = editor
        .execute(Command::from(hex_project::ClipCommand::GroupClips(vec![
            first, second,
        ])))
        .unwrap()
    else {
        panic!("inner group");
    };
    let Created::Clip(repeat) = editor
        .execute(Command::from(hex_project::ClipCommand::PlaceClip {
            track,
            asset: child,
            start: 256,
            duration: 128,
            source_offset: 0,
            source_length: 128,
            looping: false,
        }))
        .unwrap()
    else {
        panic!("repeat");
    };
    let Created::Clip(outer) = editor
        .execute(Command::from(hex_project::ClipCommand::GroupClips(vec![
            inner, repeat,
        ])))
        .unwrap()
    else {
        panic!("outer group");
    };
    let project = editor
        .project()
        .clone()
        .with_offline_assets([anchor, child])
        .unwrap();
    let report = offline_media_report(&project, None);
    assert_eq!(report.len(), 2);
    for id in [child, anchor] {
        let item = report.iter().find(|item| item.asset == id).unwrap();
        assert_eq!(
            item.usage_count, 1,
            "missing retained sample was not attributed to the group"
        );
        assert_eq!(
            item.usages,
            [MediaUsage::ArrangementClip {
                track: project.track(track).unwrap().name().into(),
                clip: project.clip(outer).unwrap().name().into()
            }]
        );
    }
}

#[test]
fn missing_media_reports_the_owner_of_a_shared_instrument_and_inactive_bindings() {
    use hex_lattice_contract::{DeviceAssetSlot, DeviceTypeId, NativeDeviceState};
    use hex_project::{
        Command, Created, DeviceComparisonAction, DeviceVariant, Editor, InstrumentAssetOwner,
    };
    let files = Files::new();
    let mut editor = Editor::new(Project::new(48000).unwrap(), 16).unwrap();
    let empty =
        NativeDeviceState::new(DeviceTypeId::from_static("test.resource"), 1, vec![0]).unwrap();
    let Created::NativeSource(source) = editor
        .execute(Command::from(
            hex_project::LinkedSourceEdit::CreateNativeSource {
                name: "rack".into(),
                devices: vec![empty],
                instrument_index: 0,
            },
        ))
        .unwrap()
    else {
        panic!("source")
    };
    let device = editor
        .project()
        .native_source(source)
        .unwrap()
        .instrument()
        .id();
    let bind = |editor: &mut Editor, generation: u8| {
        let expected = editor.project().device(device).unwrap().state().clone();
        let state = NativeDeviceState::new(expected.type_id(), 1, vec![generation])
            .unwrap()
            .with_host_metadata_from(&expected)
            .unwrap();
        let Created::Asset(id) = editor
            .execute(Command::from(
                hex_project::DeviceCommand::ImportDeviceAssetReplacingInstrument {
                    owner: InstrumentAssetOwner::Source(source),
                    device,
                    expected_state: expected,
                    path: format!("absent-{generation}.wav").into(),
                    sample_rate: 48000,
                    frames: 4,
                    state,
                    source_slot: DeviceAssetSlot::new(1).unwrap(),
                },
            ))
            .unwrap()
        else {
            panic!("asset")
        };
        id
    };
    let a = bind(&mut editor, 1);
    let check = |project: &Project, label: &str, ids: &[AssetId]| {
        let rows = report_for(project, &files.0).unwrap();
        for &id in ids {
            let item = rows.iter().find(|row| row.asset == id).unwrap();
            assert_eq!(
                item.usage_count, 1,
                "missing instrument sample had no unique owner"
            );
            assert_eq!(
                item.usages,
                [MediaUsage::Device {
                    track: label.into(),
                    device: "resource".into()
                }]
            );
        }
    };
    check(editor.project(), "rack", &[a]);
    editor
        .execute(Command::from(hex_project::DeviceCommand::CompareDevice {
            device,
            expected: DeviceVariant::A,
            action: DeviceComparisonAction::Switch,
        }))
        .unwrap();
    check(editor.project(), "rack", &[a]);
    let b = bind(&mut editor, 2);
    check(editor.project(), "rack", &[a, b]);
    for name in ["receiver", "contributor"] {
        let Created::Track(track) = editor
            .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
                name: name.into(),
            }))
            .unwrap()
        else {
            panic!("track");
        };
        editor
            .execute(Command::from(
                hex_project::LinkedSourceEdit::BindTrackSource {
                    track,
                    source: Some(source),
                },
            ))
            .unwrap();
    }
    check(editor.project(), "receiver", &[a, b]);
}

#[test]
fn offline_media_report_records_frozen_track_usage() {
    let mut editor = hex_project::Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let base = std::env::temp_dir().join("hex-offline-report");
    let other_path = base.join("Elsewhere.wav");
    let hex_project::Created::Asset(other) = editor
        .execute(hex_project::Command::from(
            hex_project::ClipCommand::AddAsset {
                path: other_path.clone(),
                sample_rate: 48_000,
                frames: 129,
            },
        ))
        .unwrap()
    else {
        panic!("asset fixture");
    };
    let hex_project::Created::Track(track) = editor
        .execute(hex_project::Command::from(
            hex_project::TrackCommand::AddTrack { name: "pad".into() },
        ))
        .unwrap()
    else {
        panic!("track fixture");
    };
    editor
        .execute(hex_project::Command::from(
            hex_project::TrackCommand::FreezeTrack {
                track,
                path: PathBuf::from("frozen/pad.wav"),
                start: 120,
                duration: 640,
                frames: 640,
            },
        ))
        .unwrap();
    let asset = editor
        .project()
        .track(track)
        .unwrap()
        .frozen()
        .unwrap()
        .asset;
    assert!(offline_media_report(editor.project(), Some(&base)).is_empty());
    let project = editor
        .project()
        .clone()
        .with_offline_assets([asset])
        .unwrap();
    let report = offline_media_report(&project, Some(&base));
    assert_eq!(report.len(), 1);
    assert_eq!(report[0].asset, asset);
    assert_eq!(report[0].expected_path, base.join("frozen/pad.wav"));
    assert_eq!(report[0].usage_count, 1);
    assert_eq!(
        report[0].usages,
        vec![MediaUsage::FrozenTrack {
            track: "pad".into()
        }]
    );
    assert_eq!(report[0].usages[0].describe(), "pad · frozen");
    let both = project.with_offline_assets([other]).unwrap();
    let all = offline_media_report(&both, Some(&base));
    assert_eq!(all.len(), 2);
    assert_eq!((all[0].asset, &all[0].expected_path), (other, &other_path));
    assert_eq!(
        (all[0].source_sample_rate, all[0].source_frames),
        (48_000, 129)
    );
    assert_eq!(all[1], report[0]);
}

#[test]
fn collected_sample_loss_refuses_save_until_explicitly_reopened_offline() {
    let files = Files::new();
    fs::write(files.0.join(".hex-project"), []).unwrap();
    let media = files.wav("samples/recorded/take.wav", 48_000, 256);
    let saved = files.0.join("song.hex");
    let service = Service::new(48_000, 16, 1 << 20).unwrap();
    let _ = next(&service);
    run(&service, Request::Import(media.clone()));
    run(&service, Request::SaveNew(saved.clone()));
    run(&service, Request::SaveCurrent);
    let before = fs::read(&saved).unwrap();
    fs::remove_file(&media).unwrap();
    service.submit(Request::SaveCurrent).unwrap();
    assert!(next(&service).error.is_some());
    assert_eq!(fs::read(&saved).unwrap(), before);
    let opened = run(&service, Request::Open(saved.clone()));
    assert_eq!(opened.state.project.offline_assets().count(), 1);
    run(&service, Request::SaveCurrent);
    assert_eq!(
        hex_storage::load(&saved)
            .unwrap()
            .assets()
            .next()
            .unwrap()
            .path(),
        Path::new("samples/recorded/take.wav")
    );
    assert!(!media.exists());
}

#[test]
fn saving_an_open_folder_with_a_missing_local_take_keeps_its_reference() {
    let files = Files::new();
    fs::write(files.0.join(".hex-project"), []).unwrap();
    let mut editor = hex_project::Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let path = Path::new("samples/recorded/take.wav");
    let hex_project::Created::Imported { asset, .. } = editor
        .execute(hex_project::Command::from(
            hex_project::ClipCommand::ImportAudioTrack {
                name: "take".into(),
                path: path.into(),
                sample_rate: 48_000,
                frames: 128,
            },
        ))
        .unwrap()
    else {
        panic!("asset")
    };
    let document = files.0.join("song.hex");
    hex_storage::save_new(&document, editor.project()).unwrap();
    let service = Service::new(48_000, 16, 1 << 20).unwrap();
    let _ = next(&service);
    let opened = run(&service, Request::Open(document.clone()));
    assert!(opened.state.project.asset_offline(asset));
    run(&service, Request::SaveCurrent);
    let (project, _) = hex_storage::load_with_token(&document).unwrap();
    assert_eq!(project.asset(asset).unwrap().path(), path);
}

#[test]
fn sampler_missing_media_opens_offline_saves_and_relinks_in_place() {
    use std::sync::Arc;
    let files = Files::new();
    let sample = files.wav("samples/lead.wav", 48_000, 256);
    let reservation = crate::ResidentNativeReservation {
        storage: hex_engine::AudioStorageLedgerReservation {
            data_rows: 512,
            handle_rows: 64,
            root_rows: 64,
            max_retained_bytes: 20_000_000,
            max_construction_peak_bytes: 30_000_000,
        },
        max_scan_frames: 4096,
    };
    let service = Service::with_native_reservation(48_000, 16, 1 << 20, reservation).unwrap();
    let initial = next(&service);
    let imported = run(
        &service,
        Request::LoadFirstSampler {
            request_id: 1,
            project_generation: initial
                .state
                .canonical_audio_source
                .as_ref()
                .unwrap()
                .context()
                .project_generation,
            revision: initial.state.revision,
            target: crate::service::SamplerLoadTarget::NewTrack { before_track: None },
            path: sample.clone(),
            cancel: Arc::new(AtomicBool::new(false)),
        },
    );
    let asset = imported.state.project.assets().next().unwrap().id();
    let saved = files.0.join("sampler-song.hex");
    run(&service, Request::SaveNew(saved.clone()));
    assert!(
        hex_storage::load(&saved)
            .unwrap()
            .asset(asset)
            .unwrap()
            .original_source()
            .is_some()
    );

    let moved = files.0.join("relocated/lead.wav");
    fs::create_dir_all(moved.parent().unwrap()).unwrap();
    fs::rename(&sample, &moved).unwrap();
    let wrong_len = files.wav("relocated/short.wav", 48_000, 128);
    let wrong_content = files.0.join("relocated/different.wav");
    hex_export::write_float_wav_new(
        &wrong_content,
        48_000,
        256,
        &AtomicBool::new(false),
        |buf| {
            buf.fill([0.5, -0.5]);
            Ok(())
        },
    )
    .unwrap();

    // Reopen with missing sampler media: opens offline, preserves device state, and compiles silently.
    let opened = run(&service, Request::Open(saved.clone()));
    assert!(opened.state.project.asset_offline(asset));
    assert!(
        opened.state.project.tracks()[0]
            .instrument()
            .is_some_and(|d| d.state().type_id() == hex_devices::sampler::state::TYPE_ID)
    );
    let offline_project = opened.state.project.clone();

    // Saving while the sampler asset is offline keeps the saved path and original source identity.
    run(&service, Request::SaveCurrent);
    let on_disk = hex_storage::load(&saved).unwrap();
    assert_eq!(on_disk.asset(asset).unwrap().path(), sample);
    assert!(on_disk.asset(asset).unwrap().original_source().is_some());

    // Wrong length or wrong PCM content is refused without altering state.
    for bad in [wrong_len, wrong_content] {
        service
            .submit(Request::RelinkMedia(BTreeMap::from([(asset, bad)])))
            .unwrap();
        let refused = next(&service);
        assert!(
            refused.error.is_some(),
            "expected refusal for mismatched file"
        );
        assert_eq!(refused.state.project, offline_project);
    }

    // Relink the exact moved original in place: asset comes back online, saves, and reopens online.
    let relinked = run(
        &service,
        Request::RelinkMedia(BTreeMap::from([(asset, moved.clone())])),
    );
    assert!(!relinked.state.project.asset_offline(asset));
    assert_eq!(relinked.state.project.asset(asset).unwrap().path(), moved);

    run(&service, Request::SaveCurrent);
    assert!(
        missing_media_report(&ProjectSource::Saved(saved.clone()))
            .unwrap()
            .is_empty()
    );
    let reopened = run(&service, Request::Open(saved));
    assert!(!reopened.state.project.asset_offline(asset));
    assert_eq!(reopened.state.project.asset(asset).unwrap().path(), moved);
}
