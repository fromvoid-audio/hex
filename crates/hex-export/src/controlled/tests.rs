//! Unit tests for controlled export progress, preroll, and cancellation.
use super::*;
use hex_lattice_contract::{DeviceTypeId, ParameterId, ParameterValue};
use hex_project::{Command, Created, Editor};

#[test]
fn bounce_progress_includes_frame_work_and_never_resets_between_outputs() {
    let job = ExportControl::default();
    let first = job.for_bounce_item(0, 2).unwrap();
    first.total.store(400, Ordering::Relaxed);
    first.advance(100);
    assert!((job.bounce_fraction() - 0.125).abs() < 0.0002);
    first.advance(300);
    assert!(job.bounce_fraction() < 0.5);
    first.finish_bounce_item();
    assert_eq!(job.bounce_fraction(), 0.5);

    let second = job.for_bounce_item(1, 2).unwrap();
    second.total.store(800, Ordering::Relaxed);
    assert_eq!(job.bounce_fraction(), 0.5);
    second.advance(400);
    assert!((job.bounce_fraction() - 0.75).abs() < 0.0002);
    assert!(job.cancel());
    assert!(second.is_cancelled());
    assert!(job.bounce_fraction() < 1.0);
}

#[test]
fn control_storage_quote_counts_owned_capacity_and_rejects_unbounded_selection() {
    let mut editor = Editor::new(hex_project::Project::new(48000).unwrap(), 1).unwrap();
    let Created::Track(track) = editor
        .execute(Command::AddTrack { name: "a".into() })
        .unwrap()
    else {
        panic!("track")
    };
    let mut selected = Vec::with_capacity(8);
    selected.push(OutputCaptureId::Track(track));
    let narrow = ExportSignal::CapturedMix(vec![OutputCaptureId::Track(track)]);
    let wide = ExportSignal::CapturedMix(selected);
    assert!(
        control_storage_allowance(Some(&wide)).unwrap()
            > control_storage_allowance(Some(&narrow)).unwrap()
    );
    let mut name = String::with_capacity(8192);
    name.push('a');
    let mut owned = ExportSignal::Stems(vec![super::super::Stem {
        id: OutputCaptureId::Track(track),
        name,
    }]);
    let large = control_storage_allowance(Some(&owned)).unwrap();
    if let ExportSignal::Stems(stems) = &mut owned {
        stems[0].name.shrink_to_fit();
    }
    assert!(large > control_storage_allowance(Some(&owned)).unwrap());
    let many = ExportSignal::Stems(vec![
        super::super::Stem {
            id: OutputCaptureId::Track(track),
            name: String::new()
        };
        128
    ]);
    let quote =
        |format, frames| control_storage_allowance_for_format(&many, format, frames).unwrap();
    let wav = quote(ExportFormat::Pcm16, 48000);
    let short = quote(ExportFormat::Flac24, 48000);
    let long = quote(ExportFormat::Flac24, 1 << 30);
    assert!(wav < short && short < long);
    assert!(long <= control_storage_allowance(Some(&many)).unwrap());
    assert!(
        crate::wav_pipeline::max_main_storage_bytes()
            >= crate::stems::flac_storage_per_stem(u64::MAX)
    );
    assert!(control_storage_allowance(Some(&ExportSignal::CapturedMix(Vec::new()))).is_err());
    assert!(
        control_storage_allowance(Some(&ExportSignal::CapturedMix(vec![
            OutputCaptureId::Track(
                track
            );
            hex_engine::MAX_OUTPUT_CAPTURES
                + 1
        ])))
        .is_err()
    );
    assert!(
        control_storage_allowance(Some(&ExportSignal::Stems(vec![super::super::Stem {
            id: OutputCaptureId::Track(track),
            name: "x".repeat(4097),
        }])))
        .is_err()
    );
}

#[test]
fn preroll_progress_cancel_and_budget_refusal_never_return_partial_history() {
    let mut editor = Editor::new(hex_project::Project::new(48000).unwrap(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(Command::AddTrack {
            name: "stateful".into(),
        })
        .unwrap()
    else {
        panic!("track")
    };
    let state = hex_engine::patch_native_device_parameter(
        &hex_engine::default_native_device_state(DeviceTypeId::from_static("hex.utility")).unwrap(),
        ParameterId::from_static(11),
        ParameterValue::Bool(true),
    )
    .unwrap();
    editor
        .execute(Command::InsertDevice {
            track,
            before: None,
            state,
        })
        .unwrap();
    let revision = Arc::new(
        PreparedRevision::prepare(
            editor.project(),
            &std::collections::BTreeMap::new(),
            Arc::new(hex_engine::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    assert!(revision.arrangement_seek_requires_preroll());
    let control = ExportControl::default();
    let result = prepare_runtime_observed(Arc::clone(&revision), None, 513, 100, &control, || {
        control.cancel();
    });
    assert!(matches!(result, Err(ExportError::Cancelled)));
    assert_eq!(
        control.progress(),
        ExportProgress {
            processed_frames: 256,
            total_frames: 613
        }
    );
    assert!(matches!(
        prepare_runtime(
            revision,
            None,
            hex_engine::MAX_ARRANGEMENT_PREROLL_FRAMES + 1,
            1,
            &ExportControl::default()
        ),
        Err(ExportError::Invalid(
            "export preroll exceeds its frame budget"
        ))
    ));
}

#[test]
fn render_prepared_with_options_preflights_collision_before_rendering() {
    let dir = crate::test_temp::TempDir::new("hex-export-preflight-collision");
    let existing = dir.join("already-here.wav");
    std::fs::write(&existing, b"existing-user-audio").unwrap();

    let project = hex_project::Project::new(48_000).unwrap();
    let revision = Arc::new(
        PreparedRevision::prepare(
            &project,
            &std::collections::BTreeMap::new(),
            Arc::new(hex_engine::SineTable::new()),
            None,
        )
        .unwrap(),
    );
    let control = ExportControl::default();
    let err = render_prepared_with_options(
        ExportJobSpec {
            path: &existing,
            revision,
            resources: None,
            start: 0,
            frames: 48_000,
            signal: ExportSignal::Main,
            format: ExportFormat::Pcm16,
            control: &control,
            publication: &Publication::CreateNew,
        },
        ExportOptions {
            target_sample_rate: Some(44_100),
            normalization: ExportNormalization::Peak { target_dbfs: -1.0 },
        },
        None,
    )
    .unwrap_err();
    assert!(matches!(
        err,
        ExportError::Io { ref source, .. } if source.kind() == io::ErrorKind::AlreadyExists
    ));
    assert_eq!(control.progress().processed_frames, 0);
    assert_eq!(std::fs::read(&existing).unwrap(), b"existing-user-audio");
}

#[test]
fn captured_sum_preserves_addition_order_and_refuses_incomplete_channels() {
    let mut out = [[42.0; 2]; 2];
    let a = [[-0.0, 1e20], [0.5, 0.25]];
    let b = [[-0.0, -1e20], [1., -0.25]];
    let c = [[-0.0, 1.], [0.0, 0.75]];
    super::mix_outputs(
        &mut out,
        [Some(&a[..]), Some(&b[..]), Some(&c[..])].into_iter(),
    )
    .unwrap();
    assert_eq!(out, [[0., 1.], [1.5, 0.75]]);
    assert_eq!(out[0][0].to_bits(), 0);
    for bad in [None, Some(&a[..1])] {
        assert!(super::mix_outputs(&mut out, [bad].into_iter()).is_err());
        assert!(super::mix_outputs(&mut out, [Some(&a[..]), bad].into_iter()).is_err());
    }
    assert!(super::mix_outputs(&mut out, std::iter::empty()).is_err());
}
