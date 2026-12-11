use super::*;
use hex_session::service::missing_media::{SearchOutcome, SearchStop};

fn assets(count: usize) -> Vec<hex_project::AssetId> {
    let mut editor =
        hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 1).unwrap();
    (0..count)
        .map(|_| {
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
            id
        })
        .collect()
}

fn rows(ids: &[hex_project::AssetId]) -> Vec<Row> {
    ids.iter()
        .map(|&asset| Row {
            media: MissingMedia {
                asset,
                expected_path: PathBuf::from("/gone/a.wav"),
                project_relative_path: None,
                source_fingerprint: None,
                source_frames: 1,
                source_sample_rate: 48_000,
                device_original: false,
                usages: Vec::new(),
                usage_count: 0,
            },
            resolution: Resolution::Missing,
        })
        .collect()
}

#[test]
fn dropping_a_panel_stops_its_queued_folder_search_before_the_first_entry() {
    use crate::test_temp::{TestTempDir, write_silent_pcm16_wav};

    let root = TestTempDir::new("missing-media-search-retirement");
    let path = root.join("a.wav");
    write_silent_pcm16_wav(&path, 1);
    let ids = assets(1);
    let make_panel = || Panel {
        target: Target::Relink,
        generation: 1,
        revision: 1,
        rows: rows(&ids),
        search: Some(Search {
            cancel: Arc::default(),
            progress: Arc::default(),
        }),
        audition_path: None,
        catalog_lookup: CatalogLookup::default(),
        catalog: None,
        note: None,
        focus: None,
        focused_once: false,
    };
    let panel = make_panel();
    let media = panel.rows[0].media.clone();
    let run = |cancel: &AtomicBool| {
        missing_media::search_folders(
            std::slice::from_ref(&media),
            &[root.path().to_path_buf()],
            missing_media::SearchLimits::default(),
            cancel,
            &AtomicUsize::default(),
        )
    };
    let old = Arc::clone(&panel.search.as_ref().unwrap().cancel);
    drop(panel);
    let replacement = make_panel();
    let stopped = run(&old);
    assert_eq!(stopped.scanned, 0);
    assert_eq!(stopped.stopped, Some(SearchStop::Cancelled));
    assert!(stopped.candidates.is_empty());
    let live = run(&replacement.search.as_ref().unwrap().cancel);
    assert_eq!(live.scanned, 1);
    assert_eq!(live.unique_match(media.asset), Some(path.as_path()));
}

#[test]
fn search_resolves_unique_lists_choices_and_flags_mismatch_without_overwriting_found() {
    let ids = assets(4);
    let mut rows = rows(&ids);
    rows[3].resolution = Resolution::Found("/kept.wav".into(), CandidateFit::Matches);
    let mut outcome = SearchOutcome {
        candidates: BTreeMap::from([
            (ids[0], vec![("/one.wav".into(), CandidateFit::Matches)]),
            (
                ids[1],
                vec![
                    ("/x/two.wav".into(), CandidateFit::Matches),
                    ("/y/two.wav".into(), CandidateFit::Matches),
                ],
            ),
            (
                ids[2],
                vec![("/three.wav".into(), CandidateFit::Mismatch("length".into()))],
            ),
            (ids[3], vec![("/other.wav".into(), CandidateFit::Matches)]),
        ]),
        scanned: 9,
        stopped: Some(SearchStop::Cancelled),
        ..SearchOutcome::default()
    };
    assert_eq!(apply_search(&mut rows, &outcome, true), 0);
    assert_eq!(
        rows[0].resolution,
        Resolution::Choices(vec!["/one.wav".into()])
    );
    assert_eq!(
        rows[1].resolution,
        Resolution::Choices(vec!["/x/two.wav".into(), "/y/two.wav".into()])
    );
    assert_eq!(
        rows[2].resolution,
        Resolution::Mismatch("/three.wav".into(), "length".into())
    );
    assert_eq!(
        rows[3].resolution,
        Resolution::Found("/kept.wav".into(), CandidateFit::Matches)
    );
    assert_eq!(
        search_summary(&outcome, 0),
        "searched 9 entries · found 0 · cancelled"
    );
    outcome.stopped = None;
    assert_eq!(apply_search(&mut rows, &outcome, true), 1);
    assert_eq!(
        rows[0].resolution,
        Resolution::Found("/one.wav".into(), CandidateFit::Matches)
    );
}

#[test]
fn capped_catalog_candidate_stays_available_for_explicit_selection() {
    let ids = assets(1);
    let mut rows = rows(&ids);
    let mut offer = CatalogOffer {
        outcome: SearchOutcome {
            candidates: BTreeMap::from([(
                ids[0],
                vec![("/a/one.wav".into(), CandidateFit::Matches)],
            )]),
            truncated_candidates: [ids[0]].into_iter().collect(),
            ..Default::default()
        },
        coverage: CatalogCoverage::Complete,
        snapshot: Weak::new(),
    };
    assert_eq!(offer.counts(&rows), (0, 1));
    assert_eq!(
        apply_search(
            &mut rows,
            &offer.outcome,
            offer.coverage == CatalogCoverage::Complete
        ),
        0
    );
    assert_eq!(
        rows[0].resolution,
        Resolution::Choices(vec!["/a/one.wav".into()])
    );
    let second = PathBuf::from("/b/one.wav");
    offer
        .outcome
        .candidates
        .get_mut(&ids[0])
        .unwrap()
        .push((second.clone(), CandidateFit::Matches));
    assert_eq!(offer.counts(&rows), (0, 1));
    rows[0].resolution = Resolution::Choices(vec![second, "/a/one.wav".into()]);
    assert_eq!(
        offer.counts(&rows),
        (0, 0),
        "reordered choices were offered again"
    );
}

#[test]
fn locate_flags_mismatch_and_applies_relative_mappings_to_unresolved_rows() {
    let ids = assets(3);
    let mut rows = rows(&ids);
    let mismatch = CandidateFit::Mismatch("sample rate".into());
    assert_eq!(
        apply_locate(&mut rows, 0, "/bad.wav".into(), mismatch, Vec::new()),
        0
    );
    assert!(matches!(rows[0].resolution, Resolution::Mismatch(..)));
    rows[2].resolution = Resolution::Found("/kept.wav".into(), CandidateFit::Matches);
    let mapped = vec![
        (ids[1], "/new/b.wav".into()),
        (ids[2], "/new/c.wav".into()),
        (ids[1], "/later.wav".into()),
    ];
    let fit = CandidateFit::Unverified("adpcm".into());
    assert_eq!(
        apply_locate(&mut rows, 0, "/new/a.wav".into(), fit.clone(), mapped),
        1
    );
    assert_eq!(
        rows[0].resolution,
        Resolution::Found("/new/a.wav".into(), fit)
    );
    assert_eq!(
        rows[1].resolution,
        Resolution::Found("/new/b.wav".into(), CandidateFit::Matches)
    );
    assert_eq!(
        rows[2].resolution,
        Resolution::Found("/kept.wav".into(), CandidateFit::Matches)
    );
}

#[test]
fn usage_label_preserves_authored_names_and_literal_marks() {
    use missing_media::MediaUsage;
    let mut row = rows(&assets(1)).pop().unwrap();
    let media = &mut row.media;
    assert_eq!(theme::text(usage_label(media)).as_ref(), "unused");
    media.device_original = true;
    assert_eq!(
        theme::text(usage_label(media)).as_ref(),
        "unused · device original"
    );
    let marked = "Cut\u{2068}B\u{2069}";
    media.usages = vec![
        MediaUsage::ArrangementClip {
            track: "DRUMS".into(),
            clip: marked.into(),
        },
        MediaUsage::SessionClip {
            track: "Kit".into(),
            scene: "Part A".into(),
            clip: "HÄT".into(),
        },
        MediaUsage::FrozenTrack {
            track: "BassDI".into(),
        },
        MediaUsage::Device {
            track: "FX".into(),
            device: "sampler".into(),
        },
    ];
    media.usage_count = 6;
    media.device_original = true;
    assert_eq!(
        theme::text(usage_label(media)).as_ref(),
        format!(
            "used in DRUMS · {marked}, Kit · Part A · HÄT, BassDI · frozen, FX · sampler +2 · device original"
        )
    );
}
