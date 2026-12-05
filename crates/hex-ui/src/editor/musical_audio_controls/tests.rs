use super::*;
#[test]
fn point_pages_clamp_to_current_clip_and_modes_dispatch_real_typed_commands() {
    assert_eq!(clamped_page(127, 2), 0);
    assert_eq!(clamped_page(127, 0), 0);
    assert_eq!(clamped_page(127, 9), 1);
    let mut editor =
        hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 32).unwrap();
    let hex_project::Created::Imported { clip, .. } = editor
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "audio".into(),
            path: "audio.wav".into(),
            sample_rate: 48_000,
            frames: 48_000,
        }))
        .unwrap()
    else {
        panic!("import")
    };
    editor
        .execute(command(editor.project(), clip, Action::Warp).unwrap())
        .unwrap();
    for (index, expected) in modes().into_iter().enumerate() {
        editor
            .execute(command(editor.project(), clip, Action::SelectMode(index as u8)).unwrap())
            .unwrap();
        assert_eq!(
            std::mem::discriminant(
                &editor
                    .project()
                    .clip(clip)
                    .unwrap()
                    .audio_edit()
                    .unwrap()
                    .domain
                    .warp
                    .as_ref()
                    .unwrap()
                    .mode
            ),
            std::mem::discriminant(&expected)
        );
    }
    editor
        .execute(command(editor.project(), clip, Action::MarkerAdd).unwrap())
        .unwrap();
    assert_eq!(
        editor
            .project()
            .clip(clip)
            .unwrap()
            .audio_edit()
            .unwrap()
            .domain
            .warp
            .as_ref()
            .unwrap()
            .markers
            .len(),
        3
    );
    editor
        .execute(command(editor.project(), clip, Action::EnvelopeAdd).unwrap())
        .unwrap();
    editor
        .execute(
            sliders::point_command(
                editor.project(),
                clip,
                sliders::SliderKey::EnvelopeGain(0),
                0.9,
            )
            .unwrap()
            .unwrap(),
        )
        .unwrap();
    assert!(
        editor
            .project()
            .clip(clip)
            .unwrap()
            .audio_edit()
            .unwrap()
            .domain
            .source_gain[0]
            .gain_q16
            < 65_536
    );
    editor
        .execute(command(editor.project(), clip, Action::EnvelopeRemove(1)).unwrap())
        .unwrap();
    let retained = editor
        .project()
        .clip(clip)
        .unwrap()
        .audio_edit()
        .unwrap()
        .domain
        .source_gain[0];
    editor
        .execute(command(editor.project(), clip, Action::EnvelopeAdd).unwrap())
        .unwrap();
    let points = &editor
        .project()
        .clip(clip)
        .unwrap()
        .audio_edit()
        .unwrap()
        .domain
        .source_gain;
    assert_eq!(points.len(), 2);
    assert!(points.contains(&retained));
}

#[test]
fn numeric_pitch_keeps_absolute_single_and_relative_selection_units() {
    let mut model =
        hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 8).unwrap();
    let hex_project::Created::Imported { clip, .. } = model
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "pitch".into(),
            path: "pitch.wav".into(),
            sample_rate: 48_000,
            frames: 48_000,
        }))
        .unwrap()
    else {
        panic!("import")
    };
    model
        .execute(Command::from(hex_project::ClipCommand::SetAudioClipPitch {
            clip,
            cents: 137,
        }))
        .unwrap();
    assert!(
        matches!(pitch_command(model.project(),clip,237.,false).unwrap().as_clip(), Some(hex_project::ClipCommand::SetAudioClipPitch {clip:id,cents:237}) if *id==clip)
    );
    assert!(
        matches!(pitch_command(model.project(),clip,237.,true).unwrap().as_clip(), Some(hex_project::ClipCommand::EditClips {clips,edit:hex_project::ClipEdit::PitchBy {cents:100}}) if *clips==vec![clip])
    );
    for value in [f64::NAN, f64::INFINITY, -4801., 4801., 0.5] {
        assert!(pitch_command(model.project(), clip, value, false).is_err());
    }
    for value in [-4800., 0., 4800.] {
        let command = pitch_command(model.project(), clip, value, false).unwrap();
        let mut oracle = hex_project::Editor::new(model.project().clone(), 8).unwrap();
        oracle.execute(command).unwrap();
        assert_eq!(
            f64::from(
                oracle
                    .project()
                    .clip(clip)
                    .unwrap()
                    .audio_edit()
                    .unwrap()
                    .domain
                    .pitch_cents
            ),
            value
        );
    }
}

#[test]
fn warp_param_and_point_sliders_validate_bounds_and_preserve_selection_deltas() {
    use sliders::SliderKey;
    let mut model =
        hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 32).unwrap();
    let hex_project::Created::Imported { clip, .. } = model
        .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
            name: "warp".into(),
            path: "warp.wav".into(),
            sample_rate: 48_000,
            frames: 48_000,
        }))
        .unwrap()
    else {
        panic!("import")
    };
    model
        .execute(command(model.project(), clip, Action::Warp).unwrap())
        .unwrap();

    // Beats envelope slider: unchanged -> None; single -> SetAudioClipWarp; multi -> EditClips relative delta.
    assert!(
        sliders::warp_param_command(
            model.project(),
            clip,
            SliderKey::BeatsEnvelope,
            100.0,
            false
        )
        .unwrap()
        .is_none()
    );
    let beats_multi =
        sliders::warp_param_command(model.project(), clip, SliderKey::BeatsEnvelope, 65.0, true)
            .unwrap()
            .unwrap();
    assert!(matches!(
        (beats_multi).as_clip(),
        Some(hex_project::ClipCommand::EditClips {
            edit: hex_project::ClipEdit::WarpAdjust {
                adjustment: hex_project::WarpAdjustment::Decay(-35)
            },
            ..
        })
    ));
    assert!(
        sliders::warp_param_command(
            model.project(),
            clip,
            SliderKey::BeatsEnvelope,
            101.0,
            false
        )
        .is_err()
    );
    assert!(
        sliders::warp_param_command(
            model.project(),
            clip,
            SliderKey::BeatsEnvelope,
            f64::NAN,
            false
        )
        .is_err()
    );

    // Texture grain (8..=200) and jitter (0..=100).
    model
        .execute(command(model.project(), clip, Action::SelectMode(3)).unwrap())
        .unwrap();
    let grain_cmd =
        sliders::warp_param_command(model.project(), clip, SliderKey::Grain, 190.0, false)
            .unwrap()
            .unwrap();
    model.execute(grain_cmd).unwrap();
    let jitter_cmd =
        sliders::warp_param_command(model.project(), clip, SliderKey::Jitter, 80.0, false)
            .unwrap()
            .unwrap();
    model.execute(jitter_cmd).unwrap();
    assert!(matches!(
        model
            .project()
            .clip(clip)
            .unwrap()
            .audio_edit()
            .unwrap()
            .domain
            .warp
            .as_ref()
            .unwrap()
            .mode,
        WarpMode::Texture {
            grain_ms: 190,
            fluctuation: 80,
            ..
        }
    ));
    assert!(
        sliders::warp_param_command(model.project(), clip, SliderKey::Grain, 7.0, false).is_err()
    );
    assert!(
        sliders::warp_param_command(model.project(), clip, SliderKey::Grain, 201.0, false).is_err()
    );

    // ComplexPro formants (0..=100) and envelope (32..=512).
    model
        .execute(command(model.project(), clip, Action::SelectMode(5)).unwrap())
        .unwrap();
    let formants_cmd =
        sliders::warp_param_command(model.project(), clip, SliderKey::Formants, 42.0, false)
            .unwrap()
            .unwrap();
    model.execute(formants_cmd).unwrap();
    let env_cmd = sliders::warp_param_command(
        model.project(),
        clip,
        SliderKey::ComplexEnvelope,
        256.0,
        false,
    )
    .unwrap()
    .unwrap();
    model.execute(env_cmd).unwrap();
    assert!(matches!(
        model
            .project()
            .clip(clip)
            .unwrap()
            .audio_edit()
            .unwrap()
            .domain
            .warp
            .as_ref()
            .unwrap()
            .mode,
        WarpMode::ComplexPro {
            formants: 42,
            envelope: 256
        }
    ));
    assert!(
        sliders::warp_param_command(
            model.project(),
            clip,
            SliderKey::ComplexEnvelope,
            31.0,
            false
        )
        .is_err()
    );

    // Marker frame/beat and source gain envelope sliders obey neighbor/range bounds.
    model
        .execute(command(model.project(), clip, Action::MarkerAdd).unwrap())
        .unwrap();
    let move_frame =
        sliders::point_command(model.project(), clip, SliderKey::MarkerFrame(1), 20_000.0)
            .unwrap()
            .unwrap();
    model.execute(move_frame).unwrap();
    assert_eq!(
        model
            .project()
            .clip(clip)
            .unwrap()
            .audio_edit()
            .unwrap()
            .domain
            .warp
            .as_ref()
            .unwrap()
            .markers[1]
            .source_frame,
        20_000
    );
    assert!(sliders::point_command(model.project(), clip, SliderKey::MarkerFrame(1), 0.0).is_err());
    let move_beat = sliders::point_command(model.project(), clip, SliderKey::MarkerBeat(2), 4.0)
        .unwrap()
        .unwrap();
    model.execute(move_beat).unwrap();
    assert_eq!(
        model
            .project()
            .clip(clip)
            .unwrap()
            .audio_edit()
            .unwrap()
            .domain
            .warp
            .as_ref()
            .unwrap()
            .markers[2]
            .beat,
        BeatTime::from_quarters(4).unwrap()
    );
    assert!(sliders::point_command(model.project(), clip, SliderKey::MarkerBeat(2), 0.0).is_err());

    model
        .execute(command(model.project(), clip, Action::EnvelopeAdd).unwrap())
        .unwrap();
    let gain_cmd = sliders::point_command(model.project(), clip, SliderKey::EnvelopeGain(0), 0.5)
        .unwrap()
        .unwrap();
    model.execute(gain_cmd).unwrap();
    assert_eq!(
        model
            .project()
            .clip(clip)
            .unwrap()
            .audio_edit()
            .unwrap()
            .domain
            .source_gain[0]
            .gain_q16,
        32_768
    );
    assert!(
        sliders::point_command(model.project(), clip, SliderKey::EnvelopeGain(0), 5.0).is_err()
    );
}
