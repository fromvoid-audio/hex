use crate::{AudioEventEdit, Clip, ClipFade, Command, Created, Editor, Project};

fn imported(frames: u64, fade: ClipFade) -> (Editor, crate::ClipId) {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Imported { clip, .. } = editor
        .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
            name: "test".into(),
            path: "test.wav".into(),
            sample_rate: 48_000,
            frames,
        }))
        .unwrap()
    else {
        panic!("fixture")
    };
    editor
        .execute(Command::from(crate::ClipCommand::SetClipFadeEnvelope {
            clip,
            fade,
        }))
        .unwrap();
    (editor, clip)
}

// Product of the inner event fade (root clock) and the part's own clip fade.
fn gain(part: &Clip, frame: u64) -> f32 {
    let Some(edit) = part.audio_edit() else {
        return part.fade().gain_at(frame);
    };
    let root = edit.view_start + frame;
    let events = part.audio_events();
    let event = events
        .events
        .iter()
        .find(|event| event.start <= root && root < event.end)
        .unwrap();
    let inner = event.fade.map_or(1.0, |fade| {
        fade.shape()
            .gain_at(event.source_start + (root - event.start) - fade.source_start())
    });
    let outer = root
        .checked_sub(edit.domain.fade_start)
        .map_or(0.0, |age| edit.domain.fade.gain_at(age));
    inner * outer
}

fn split(fade: ClipFade, cut: u64) -> (Editor, crate::ClipId, crate::ClipId, Clip) {
    let (mut editor, clip) = imported(fade.span(), fade);
    let original = editor.project().clip(clip).unwrap().clone();
    let Created::Clip(right) = editor
        .execute(Command::from(crate::ClipCommand::SplitClip {
            clip,
            frame: cut,
        }))
        .unwrap()
    else {
        panic!("split")
    };
    (editor, clip, right, original)
}

#[test]
fn split_anchors_every_part_fade_to_its_corners_with_one_step_history() {
    let linear = ClipFade::new(100, 0, 40, 30).unwrap();
    let shaped = linear
        .with_shape(5, 7, 600, -400)
        .unwrap()
        .with_curve_positions(300, 800)
        .unwrap();
    let overlapping = ClipFade::new(100, 0, 70, 60)
        .unwrap()
        .with_shape(0, 0, -300, 200)
        .unwrap();
    // Inside fade-in, inside fade-out, at ramp boundaries, between ramps, and
    // through overlapping ramps: every cut keeps both halves corner-anchored.
    for (fade, cut) in [
        (linear, 20),
        (linear, 85),
        (linear, 40),
        (linear, 70),
        (linear, 55),
        (shaped, 3),
        (shaped, 30),
        (shaped, 45),
        (shaped, 95),
        (overlapping, 50),
    ] {
        let (mut editor, left, right, original) = split(fade, cut);
        let project = editor.project();
        let parts = [project.clip(left).unwrap(), project.clip(right).unwrap()];
        for part in parts {
            let local = part.retained_fade();
            assert_eq!(
                (
                    local.offset(),
                    local.span(),
                    local.in_start(),
                    local.out_end_offset()
                ),
                (0, part.duration(), 0, 0),
                "split must anchor fade to part corners ({fade:?} cut {cut})"
            );
            assert!(part.audio_edit().is_none());
            for frame in 0..part.duration() {
                assert_eq!(gain(part, frame), local.gain_at(frame));
            }
        }
        // Legacy silent endpoints move to the corners first. Every other cut
        // leaves both parts on the original curve, apart from the kink where
        // two ramps that already overlapped are cut together.
        if fade.in_start() == 0 {
            let tolerance = if fade == overlapping { 0.06 } else { 0.001 };
            for part in parts {
                for frame in 0..part.duration() {
                    let expected = fade.gain_at(part.start() + frame);
                    let error = (gain(part, frame) - expected).abs();
                    assert!(
                        error <= tolerance,
                        "cut {cut} at {}: {error}",
                        part.start() + frame
                    );
                }
            }
        }
        assert!(editor.undo());
        assert_eq!(
            editor.project().tracks()[0].clips(),
            std::slice::from_ref(&original)
        );
        assert!(editor.redo());
        assert_eq!(editor.project().tracks()[0].clips().len(), 2);
    }
}

#[test]
fn repeated_cuts_on_faded_clips_stay_corner_anchored_without_inventing_inner_event_fades() {
    let (mut editor, left, right, _) = split(ClipFade::new(100, 0, 40, 30).unwrap(), 20);
    let Created::Clip(right_tail) = editor
        .execute(Command::from(crate::ClipCommand::SplitClip {
            clip: right,
            frame: 85,
        }))
        .unwrap()
    else {
        panic!("second split")
    };
    let project = editor.project();
    let left_clip = project.clip(left).unwrap();
    let middle_clip = project.clip(right).unwrap();
    let tail_clip = project.clip(right_tail).unwrap();
    for (part, expected_in, expected_out) in [
        (left_clip, 20, 20),
        (middle_clip, 20, 15),
        (tail_clip, 15, 15),
    ] {
        let fade = part.retained_fade();
        assert_eq!(
            (
                fade.offset(),
                fade.span(),
                fade.in_start(),
                fade.out_end_offset(),
                fade.fade_in(),
                fade.fade_out()
            ),
            (0, part.duration(), 0, 0, expected_in, expected_out)
        );
        assert!(
            part.audio_events()
                .events
                .iter()
                .all(|event| event.fade.is_none())
        );
    }
    assert!(editor.undo());
    assert!(editor.undo());
}

#[test]
fn looped_and_event_edited_clips_reanchor_fades_at_corners_on_split() {
    let (mut editor, clip) = imported(100, ClipFade::new(100, 0, 40, 30).unwrap());
    editor
        .execute(Command::from(crate::ClipCommand::SetClipLooping {
            clip,
            looping: true,
        }))
        .unwrap();
    let Created::Clip(right) = editor
        .execute(Command::from(crate::ClipCommand::SplitClip {
            clip,
            frame: 20,
        }))
        .unwrap()
    else {
        panic!("split")
    };
    let left_part = editor.project().clip(clip).unwrap();
    let right_part = editor.project().clip(right).unwrap();
    assert!(left_part.audio_edit().is_none());
    assert!(right_part.audio_edit().is_none());
    assert_eq!(
        (
            left_part.fade().offset(),
            left_part.fade().span(),
            left_part.fade().fade_in(),
            left_part.fade().fade_out()
        ),
        (0, 20, 20, 20)
    );
    assert_eq!(
        (
            right_part.fade().offset(),
            right_part.fade().span(),
            right_part.fade().fade_in(),
            right_part.fade().fade_out()
        ),
        (0, 80, 20, 30)
    );

    let (mut editor, clip) = imported(100, ClipFade::new(100, 0, 40, 30).unwrap());
    editor
        .execute(Command::from(crate::ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::Split { at: 60 },
        }))
        .unwrap();
    let before = editor.project().clip(clip).unwrap().audio_events();
    let Created::Clip(right) = editor
        .execute(Command::from(crate::ClipCommand::SplitClip {
            clip,
            frame: 20,
        }))
        .unwrap()
    else {
        panic!("split")
    };
    assert_eq!(editor.project().clip(clip).unwrap().audio_events(), before);
    let left_fade = editor.project().clip(clip).unwrap().retained_fade();
    let right_fade = editor.project().clip(right).unwrap().retained_fade();
    assert_eq!(
        (
            left_fade.offset(),
            left_fade.span(),
            left_fade.in_start(),
            left_fade.out_end_offset(),
            left_fade.fade_in(),
            left_fade.fade_out()
        ),
        (0, 20, 0, 0, 20, 20)
    );
    assert_eq!(
        (
            right_fade.offset(),
            right_fade.span(),
            right_fade.in_start(),
            right_fade.out_end_offset(),
            right_fade.fade_in(),
            right_fade.fade_out()
        ),
        (0, 80, 0, 0, 20, 30)
    );
}

#[test]
fn delete_time_range_on_outer_fade_clips_anchors_surviving_fades_to_corners() {
    for mode in ["plain", "pitched", "warped"] {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Imported { track, clip, .. } = editor
            .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
                name: "clip".into(),
                path: "clip.wav".into(),
                sample_rate: 48_000,
                frames: 96_000,
            }))
            .unwrap()
        else {
            panic!("import")
        };
        match mode {
            "plain" => {}
            "pitched" => {
                editor
                    .execute(Command::from(crate::ClipCommand::SetAudioClipPitch {
                        clip,
                        cents: 120,
                    }))
                    .unwrap();
            }
            "warped" => {
                let settings = crate::default_audio_warp(
                    editor.project().clip(clip).unwrap(),
                    editor.project().tempo_map(),
                    crate::WarpMode::Beats {
                        preserve: crate::BeatsPreserve::Transients,
                        tail: crate::BeatsTail::Forward,
                        decay: 100,
                    },
                )
                .unwrap();
                editor
                    .execute(Command::from(crate::ClipCommand::SetAudioClipWarp {
                        clip,
                        settings: Some(settings),
                    }))
                    .unwrap();
                editor
                    .execute(Command::from(crate::ClipCommand::SetAudioClipMusical {
                        clip,
                        enabled: true,
                    }))
                    .unwrap();
            }
            _ => unreachable!(),
        }
        let fade = ClipFade::new(96_000, 0, 12_000, 14_000)
            .unwrap()
            .with_shape(0, 0, -250, 300)
            .unwrap()
            .with_curve_positions(400, 650)
            .unwrap()
            .with_curve_laws([ClipFade::DEFAULT_S_CURVE, ClipFade::DEFAULT_S_CURVE]);
        editor
            .execute(Command::from(crate::ClipCommand::SetClipFadeEnvelope {
                clip,
                fade,
            }))
            .unwrap();
        let before = editor.project().clip(clip).unwrap().clone();

        // 1. Delete the right end (covering the entire fade-out).
        editor
            .execute(Command::from(crate::ClipCommand::DeleteTimeRange {
                range: crate::TimeRange::new(vec![track], 72_000, 120_000).unwrap(),
            }))
            .unwrap();
        let left = editor.project().clip(clip).unwrap();
        let left_fade = left.retained_fade();
        assert_eq!(
            (
                left.duration(),
                left_fade.offset(),
                left_fade.span(),
                left_fade.in_start(),
                left_fade.out_end_offset(),
                left_fade.fade_in(),
                left_fade.fade_out(),
                left_fade.in_curve(),
                left_fade.in_position(),
                left_fade.curve_laws(),
            ),
            (
                72_000,
                0,
                72_000,
                0,
                0,
                12_000,
                0,
                -250,
                400,
                [ClipFade::DEFAULT_S_CURVE, crate::FadeCurveLaw::Linear],
            ),
            "right-end delete ({mode})"
        );
        if let Some(outer) = left
            .projected_outer_fade(editor.project().tempo_map())
            .unwrap()
        {
            for frame in [0, 6_000, 11_999, 60_000, 71_999] {
                assert_eq!(
                    outer.gain_at(frame).unwrap(),
                    left_fade.gain_at(frame),
                    "right-end delete ({mode}) frame {frame}"
                );
            }
        }
        assert!(editor.undo());
        assert_eq!(editor.project().clip(clip).unwrap(), &before);

        // 2. Delete the left end (covering the entire fade-in).
        editor
            .execute(Command::from(crate::ClipCommand::DeleteTimeRange {
                range: crate::TimeRange::new(vec![track], 0, 24_000).unwrap(),
            }))
            .unwrap();
        let right = editor.project().clip(clip).unwrap();
        let right_fade = right.retained_fade();
        assert_eq!(
            (
                right.start(),
                right.duration(),
                right_fade.offset(),
                right_fade.span(),
                right_fade.in_start(),
                right_fade.out_end_offset(),
                right_fade.fade_in(),
                right_fade.fade_out(),
                right_fade.out_curve(),
                right_fade.out_position(),
                right_fade.curve_laws(),
            ),
            (
                24_000,
                72_000,
                0,
                72_000,
                0,
                0,
                0,
                14_000,
                300,
                650,
                [crate::FadeCurveLaw::Linear, ClipFade::DEFAULT_S_CURVE],
            ),
            "left-end delete ({mode})"
        );
        if let Some(outer) = right
            .projected_outer_fade(editor.project().tempo_map())
            .unwrap()
        {
            for local in [0, 12_000, 58_000, 65_000, 71_999] {
                assert_eq!(
                    outer.gain_at(right.start() + local).unwrap(),
                    right_fade.gain_at(local),
                    "left-end delete ({mode}) local {local}"
                );
            }
        }
        assert!(editor.undo());

        // 3. Delete the middle (producing two corner-anchored halves).
        editor
            .execute(Command::from(crate::ClipCommand::DeleteTimeRange {
                range: crate::TimeRange::new(vec![track], 36_000, 60_000).unwrap(),
            }))
            .unwrap();
        let clips = editor.project().track(track).unwrap().clips();
        assert_eq!(clips.len(), 2, "middle delete ({mode})");
        assert_eq!(
            (
                clips[0].retained_fade().offset(),
                clips[0].retained_fade().span(),
                clips[0].retained_fade().fade_in(),
                clips[0].retained_fade().fade_out(),
            ),
            (0, 36_000, 12_000, 0),
            "middle delete left ({mode})"
        );
        assert_eq!(
            (
                clips[1].retained_fade().offset(),
                clips[1].retained_fade().span(),
                clips[1].retained_fade().fade_in(),
                clips[1].retained_fade().fade_out(),
            ),
            (0, 36_000, 0, 14_000),
            "middle delete right ({mode})"
        );
    }
}

#[test]
fn visible_corner_fade_omits_hidden_ramps_on_retained_section_fragments() {
    for musical in [false, true] {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
        let Created::Imported { clip, .. } = editor
            .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
                name: "clip".into(),
                path: "clip.wav".into(),
                sample_rate: 48_000,
                frames: 96_000,
            }))
            .unwrap()
        else {
            panic!("import")
        };
        editor
            .execute(Command::from(crate::ClipCommand::SetAudioClipPitch {
                clip,
                cents: 100,
            }))
            .unwrap();
        if musical {
            editor
                .execute(Command::from(crate::ClipCommand::SetAudioClipMusical {
                    clip,
                    enabled: true,
                }))
                .unwrap();
        }
        let fade = ClipFade::new(96_000, 0, 10_000, 12_000)
            .unwrap()
            .with_curve_laws([ClipFade::DEFAULT_S_CURVE, ClipFade::DEFAULT_S_CURVE]);
        editor
            .execute(Command::from(crate::ClipCommand::SetClipFadeEnvelope {
                clip,
                fade,
            }))
            .unwrap();
        let tempo = editor.project().tempo_map();
        let original = editor.project().clip(clip).unwrap();

        // Retained left fragment [0, 72_000) excludes the fade-out [84_000, 96_000).
        let left =
            crate::edit::retained_audio_fragment(original, 0, 72_000, crate::ClipId(100), tempo)
                .unwrap();
        let left_visible = left.visible_corner_fade(tempo).unwrap();
        assert_eq!(
            (
                left_visible.offset(),
                left_visible.span(),
                left_visible.fade_in(),
                left_visible.fade_out(),
            ),
            (0, 72_000, 10_000, 0),
            "section left fragment (musical={musical})"
        );

        // Retained right fragment [24_000, 96_000) excludes the fade-in [0, 10_000).
        let right = crate::edit::retained_audio_fragment(
            original,
            24_000,
            96_000,
            crate::ClipId(101),
            tempo,
        )
        .unwrap();
        let right_visible = right.visible_corner_fade(tempo).unwrap();
        assert_eq!(
            (
                right_visible.offset(),
                right_visible.span(),
                right_visible.fade_in(),
                right_visible.fade_out(),
            ),
            (0, 72_000, 0, 12_000),
            "section right fragment (musical={musical})"
        );

        // Retained middle fragment [24_000, 72_000) excludes both ramps.
        let middle = crate::edit::retained_audio_fragment(
            original,
            24_000,
            72_000,
            crate::ClipId(102),
            tempo,
        )
        .unwrap();
        let middle_visible = middle.visible_corner_fade(tempo).unwrap();
        assert!(
            middle_visible.is_neutral(),
            "section middle fragment must be neutral (musical={musical})"
        );
    }
}

#[test]
fn reversed_fragments_keep_only_the_forward_destination_ramps() {
    let (mut editor, clip) = imported(96_000, ClipFade::new(96_000, 0, 10_000, 12_000).unwrap());
    for command in [
        crate::ClipCommand::SetAudioClipMusical {
            clip,
            enabled: true,
        },
        crate::ClipCommand::ReverseClips(vec![clip]),
    ] {
        editor.execute(Command::from(command)).unwrap();
    }
    let tempo = editor.project().tempo_map();
    let original = editor.project().clip(clip).unwrap();
    assert!(original.audio_edit().unwrap().content_view.is_some());
    for (start, end, expected) in [
        (0, 24_000, (10_000, 0)),
        (24_000, 72_000, (0, 0)),
        (72_000, 96_000, (0, 12_000)),
    ] {
        let part =
            crate::edit::retained_audio_fragment(original, start, end, crate::ClipId(100), tempo)
                .unwrap();
        let fade = part.visible_corner_fade(tempo).unwrap();
        assert_eq!(
            (fade.fade_in(), fade.fade_out()),
            expected,
            "fragment {start}..{end}"
        );
    }
}

#[test]
fn split_auto_fades_new_edges_and_preserves_outer_shapes_in_one_undo() {
    let outer = ClipFade::new(1_000, 0, 100, 140)
        .unwrap()
        .with_shape(0, 0, 300, -300)
        .unwrap();
    let (mut editor, clip) = imported(1_000, outer);
    let Created::Clip(right) = editor
        .execute(Command::from(crate::ClipCommand::SplitWithAutoFade {
            target: crate::SplitTarget::Clip { clip, frame: 400 },
            milliseconds: 5,
        }))
        .unwrap()
    else {
        panic!("split")
    };
    let left = editor.project().clip(clip).unwrap().fade();
    let right_fade = editor.project().clip(right).unwrap().fade();
    assert_eq!(
        left.curve_laws(),
        [outer.curve_laws()[0], ClipFade::DEFAULT_S_CURVE]
    );
    assert_eq!(
        right_fade.curve_laws(),
        [ClipFade::DEFAULT_S_CURVE, outer.curve_laws()[1]]
    );
    assert_eq!(
        (left.fade_in(), left.fade_out(), left.in_curve()),
        (100, 240, 300)
    );
    assert_eq!(
        (
            right_fade.fade_in(),
            right_fade.fade_out(),
            right_fade.out_curve()
        ),
        (240, 140, -300)
    );
    assert!(editor.undo());
    assert_eq!(editor.project().clip(clip).unwrap().fade(), outer);
    assert!(editor.project().clip(right).is_none());
}

#[test]
fn default_clip_fades_ease_at_both_ends_and_survive_history() {
    let (mut editor, clip) = imported(2_000, ClipFade::neutral(2_000).unwrap());
    editor
        .execute(Command::from(crate::ClipCommand::FadeUnfadedClips {
            clips: vec![clip],
            milliseconds: 5,
        }))
        .unwrap();
    let fade = editor.project().clip(clip).unwrap().fade();
    assert_eq!(fade.curve_laws(), [ClipFade::DEFAULT_S_CURVE; 2]);
    // The quarter point distinguishes a smooth ramp from a straight one.
    assert!((fade.gain_at(60) - 0.15625).abs() < 0.003);
    assert_eq!(fade.gain_at(60), fade.gain_at(1_939));
    assert!(editor.undo());
    assert!(editor.project().clip(clip).unwrap().fade().is_neutral());
    assert!(editor.redo());
    assert_eq!(editor.project().clip(clip).unwrap().fade(), fade);
}

#[test]
fn range_auto_fades_both_corners_of_short_middle_and_manual_skips_existing_fades() {
    let (mut editor, clip) = imported(2_000, ClipFade::neutral(2_000).unwrap());
    let track = editor.project().tracks()[0].id();
    let range = crate::TimeRange::new(vec![track], 800, 900).unwrap();
    editor
        .execute(Command::from(crate::ClipCommand::SplitWithAutoFade {
            target: crate::SplitTarget::Range(range),
            milliseconds: 5,
        }))
        .unwrap();
    let clips = editor.project().track(track).unwrap().clips();
    let middle = clips.iter().find(|c| c.start() == 800).unwrap();
    assert_eq!(middle.fade().curve_laws(), [ClipFade::DEFAULT_S_CURVE; 2]);
    assert_eq!(
        (middle.fade().fade_in(), middle.fade().fade_out()),
        (50, 50)
    );
    let before = editor.project().snapshot();
    editor
        .execute(Command::from(crate::ClipCommand::FadeUnfadedClips {
            clips: vec![clip, middle.id()],
            milliseconds: 20,
        }))
        .unwrap();
    assert_eq!(editor.project().snapshot(), before);
    assert!(editor.undo());
    editor
        .execute(Command::from(crate::ClipCommand::FadeUnfadedClips {
            clips: vec![clip],
            milliseconds: 5,
        }))
        .unwrap();
    let fade = editor.project().clip(clip).unwrap().fade();
    assert_eq!((fade.fade_in(), fade.fade_out()), (240, 240));
}

#[test]
fn event_range_auto_fades_only_new_edges_and_keeps_manual_corners() {
    let (mut editor, clip) = imported(2000, ClipFade::neutral(2000).unwrap());
    let edit = |operation| Command::from(crate::ClipCommand::EditAudioEvents { clip, operation });
    let shape = ClipFade::new(2000, 0, 320, 400)
        .unwrap()
        .with_shape(0, 0, -300, 400)
        .unwrap();
    editor
        .execute(edit(AudioEventEdit::SetFade {
            event: 1,
            fade: Some(crate::AudioEventFade::new(0, shape).unwrap()),
        }))
        .unwrap();
    let before = editor.project().clone();
    let split = AudioEventEdit::SplitWithAutoFade {
        start: 800,
        end: Some(900),
        milliseconds: 5,
    };
    editor.execute(edit(split)).unwrap();
    let after = editor.project().clone();
    let events = after.clip(clip).unwrap().audio_events();
    assert_eq!(events.events.len(), 3);
    for (event, (incoming, outgoing)) in
        events.events.iter().zip([(320, 240), (50, 50), (240, 400)])
    {
        let fade = event.fade.unwrap();
        assert_eq!(fade.source_start(), event.source_start);
        assert_eq!(fade.shape().span(), event.length());
        assert_eq!(
            (fade.shape().fade_in(), fade.shape().fade_out()),
            (incoming, outgoing)
        );
    }
    let laws = |i: usize| events.events[i].fade.unwrap().shape().curve_laws();
    assert_eq!(laws(0), [shape.curve_laws()[0], ClipFade::DEFAULT_S_CURVE]);
    assert_eq!(laws(1), [ClipFade::DEFAULT_S_CURVE; 2]);
    assert_eq!(laws(2), [ClipFade::DEFAULT_S_CURVE, shape.curve_laws()[1]]);
    assert_eq!(events.events[0].fade.unwrap().shape().in_curve(), -300);
    assert_eq!(events.events[2].fade.unwrap().shape().out_curve(), 400);
    assert!(editor.undo());
    assert_eq!(editor.project(), &before);
    assert!(editor.redo());
    assert_eq!(editor.project(), &after);
    editor
        .execute(edit(AudioEventEdit::Split { at: 1200 }))
        .unwrap();
    let existing = editor.project().clone();
    editor
        .execute(edit(AudioEventEdit::SplitWithAutoFade {
            start: 1200,
            end: None,
            milliseconds: 5,
        }))
        .unwrap();
    assert_eq!(editor.project(), &existing);
    assert!(
        editor
            .execute(edit(AudioEventEdit::SplitWithAutoFade {
                start: 600,
                end: None,
                milliseconds: 0
            }))
            .is_err()
    );
    assert_eq!(editor.project(), &existing);
}

#[test]
fn musical_event_auto_fade_uses_milliseconds_in_the_processing_clock() {
    let (mut editor, clip) = imported(96000, ClipFade::neutral(96000).unwrap());
    editor
        .execute(Command::from(crate::ClipCommand::SetAudioClipMusical {
            clip,
            enabled: true,
        }))
        .unwrap();
    let root = editor.project().clip(clip).unwrap().audio_event_root();
    assert!(matches!(
        root.domain.clock,
        crate::AudioDomainClock::Beats(_)
    ));
    let cut = root.domain.clock.length() / 2;
    editor
        .execute(Command::from(crate::ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::SplitWithAutoFade {
                start: cut,
                end: None,
                milliseconds: 10,
            },
        }))
        .unwrap();
    let events = editor.project().clip(clip).unwrap().audio_events();
    let frame = |pos| {
        root.root_frame_at(pos, editor.project().tempo_map())
            .unwrap()
    };
    let left = events.events[0].fade.unwrap().shape().fade_out();
    let right = events.events[1].fade.unwrap().shape().fade_in();
    assert_eq!(frame(cut) - frame(cut - left), 480);
    assert_eq!(frame(cut + right) - frame(cut), 480);
}

#[test]
fn dragged_ranges_fade_only_cut_edges_including_overwrites_and_overlaps() {
    let outer = ClipFade::new(6_000, 0, 100, 140).unwrap();
    let (mut editor, clip) = imported(6_000, outer);
    // Keep a 400-frame cut legal while still clamping two 240-frame fades.
    editor
        .execute(Command::from(crate::TrackCommand::SetTempoPoint {
            beat: crate::BeatTime::ZERO,
            tempo: crate::Tempo::new(480_000_000).unwrap(),
        }))
        .unwrap();
    let track = editor.project().tracks()[0].id();
    let before = editor.project().clone();
    for (destination, enabled, expected) in [
        (
            3600,
            true,
            vec![
                (0, 100, 240),
                (2000, 240, 240),
                (3600, 200, 200),
                (4000, 240, 140),
            ],
        ),
        (
            1800,
            true,
            vec![(0, 100, 240), (1800, 200, 200), (2200, 240, 140)],
        ),
        (
            3600,
            false,
            vec![(0, 100, 0), (2000, 0, 0), (3600, 0, 0), (4000, 0, 140)],
        ),
    ] {
        let range = crate::TimeRange::new(vec![track], 1600, 2000)
            .unwrap()
            .with_transfer_fade(enabled.then_some(5));
        editor
            .execute(
                Command::from(crate::ClipCommand::MoveTimeRange {
                    range,
                    track,
                    frame: destination,
                })
                .with_locked_automation(true),
            )
            .unwrap();
        let mut actual = editor
            .project()
            .track(track)
            .unwrap()
            .clips()
            .iter()
            .map(|c| (c.start(), c.fade().fade_in(), c.fade().fade_out()))
            .collect::<Vec<_>>();
        actual.sort_unstable();
        assert_eq!(actual, expected);
        assert!(editor.undo());
        assert_eq!(editor.project().tracks(), before.tracks());
    }
    let range = crate::TimeRange::new(vec![track], 1600, 2000)
        .unwrap()
        .with_transfer_fade(Some(5));
    editor
        .execute(Command::from(
            crate::ClipCommand::CopyTimeRangeToNewTracks {
                range,
                before_track: None,
                frame: 1800,
                initial_gain: None,
            },
        ))
        .unwrap();
    assert_eq!(editor.project().clip(clip), before.clip(clip));
    let copied = editor.project().tracks()[1].clips()[0].fade();
    assert_eq!((copied.fade_in(), copied.fade_out()), (200, 200));
    assert!(editor.undo());
    assert_eq!(editor.project().tracks(), before.tracks());
}

#[test]
fn repeating_an_edited_one_shot_keeps_clip_fades_on_the_outside() {
    use crate::{AudioEventFade, AudioViewResizeOperation, ClipCommand, preview_audio_view_resize};

    let fade = ClipFade::new(100, 0, 20, 30).unwrap();
    let (mut editor, clip) = imported(100, fade);
    let inner = AudioEventFade::new(0, ClipFade::new(100, 0, 5, 6).unwrap()).unwrap();
    editor
        .execute(Command::from(ClipCommand::EditAudioEvents {
            clip,
            operation: AudioEventEdit::SetFade {
                event: 1,
                fade: Some(inner),
            },
        }))
        .unwrap();
    let mut moved = editor.project().clip(clip).unwrap().clone();
    moved.start = 250;
    let left = preview_audio_view_resize(
        &moved,
        editor.project().tempo_map(),
        100,
        AudioViewResizeOperation::RepeatOuterStart { project_frame: 0 },
    )
    .unwrap();
    assert_eq!(left.audio_events().events[0].fade, Some(inner));
    assert_eq!(left.retained_fade(), ClipFade::new(350, 0, 20, 30).unwrap());
    assert_eq!(
        left.projected_outer_fade(editor.project().tempo_map())
            .unwrap()
            .unwrap()
            .gain_at(250)
            .unwrap(),
        1.0
    );

    let before = editor.project().clip(clip).unwrap().clone();
    let operation = AudioViewResizeOperation::RepeatOuterEnd { project_frame: 350 };
    let preview =
        preview_audio_view_resize(&before, editor.project().tempo_map(), 100, operation).unwrap();
    editor
        .execute(Command::from(ClipCommand::ResizeAudioClipView {
            clip,
            operation,
        }))
        .unwrap();
    let after = editor.project().clip(clip).unwrap();
    assert_eq!(after, &preview);
    assert_eq!(after.audio_events().events[0].fade, Some(inner));
    assert_eq!(
        after.retained_fade(),
        ClipFade::new(350, 0, 20, 30).unwrap()
    );
    let outer = after
        .projected_outer_fade(editor.project().tempo_map())
        .unwrap()
        .unwrap();
    for frame in [0, 19, 99, 100, 199, 200, 300, 320, 349] {
        assert_eq!(
            outer.gain_at(frame).unwrap(),
            after.retained_fade().gain_at(frame)
        );
    }
    assert!(editor.undo());
    assert_eq!(editor.project().clip(clip), Some(&before));
    assert!(editor.redo());
    assert_eq!(editor.project().clip(clip), Some(&preview));
}

/// Audible gain of every arrangement clip compared with the uncut original.
/// Returns the largest difference over the frames the victim still covers.
fn worst_retained_gain(editor: &Editor, original: &ClipFade, placed: crate::ClipId) -> f32 {
    let mut worst = 0.0_f32;
    for part in editor.project().tracks()[0].clips() {
        if part.id() == placed {
            continue;
        }
        for frame in 0..part.duration() {
            let expected = original.gain_at(part.start() + frame);
            worst = worst.max((gain(part, frame) - expected).abs());
        }
    }
    worst
}

/// Move a second clip of `length` frames onto `start` of the faded clip.
fn overlap(fade: ClipFade, start: u64, length: u64) -> (Editor, crate::ClipId, crate::ClipId) {
    let (mut editor, clip) = imported(fade.span(), fade);
    let track = editor.project().tracks()[0].id();
    let asset = editor.project().clip(clip).unwrap().asset();
    let Created::Clip(placed) = editor
        .execute(Command::from(crate::ClipCommand::PlaceClip {
            track,
            asset,
            start: fade.span() * 2,
            duration: length,
            source_offset: 0,
            source_length: length,
            looping: false,
        }))
        .unwrap()
    else {
        panic!("place")
    };
    editor
        .execute(Command::from(crate::ClipCommand::MoveClip {
            clip: placed,
            track,
            start,
        }))
        .unwrap();
    (editor, clip, placed)
}

#[test]
fn overlapping_a_fade_keeps_the_remaining_part_of_its_curve() {
    let linear = |fade_in, fade_out| ClipFade::new(48_000, 0, fade_in, fade_out).unwrap();
    let curved = |fade: ClipFade| fade.with_curve_laws([ClipFade::DEFAULT_S_CURVE; 2]);
    let raised = |fade: ClipFade| fade.with_endpoint_floors(300, 400).unwrap();
    let bent = |fade: ClipFade| fade.with_shape(0, 0, 400, -400).unwrap();
    for (name, base, tolerance) in [
        ("linear", linear(20_000, 20_000), 0.001),
        ("bent", bent(linear(20_000, 20_000)), 0.002),
        ("raised", raised(linear(20_000, 20_000)), 0.001),
        ("s curve", curved(linear(20_000, 20_000)), 0.02),
        (
            "raised s curve",
            raised(curved(linear(20_000, 20_000))),
            0.02,
        ),
    ] {
        // Over the end of the fade out, the start of the fade in, inside
        // either ramp, and across the middle into both ramps.
        for (start, length) in [
            (38_000, 10_000),
            (0, 10_000),
            (34_000, 6_000),
            (8_000, 6_000),
            (10_000, 28_000),
        ] {
            let (mut editor, clip, placed) = overlap(base, start, length);
            let worst = worst_retained_gain(&editor, &base, placed);
            assert!(worst <= tolerance, "{name} {start}+{length}: {worst}");
            for part in editor.project().tracks()[0].clips() {
                let local = part.retained_fade();
                assert_eq!((local.offset(), local.span()), (0, part.duration()));
                assert_eq!((local.in_start(), local.out_end_offset()), (0, 0));
            }
            let after = editor.project().clone();
            assert!(editor.undo());
            assert_eq!(editor.project().clip(clip).unwrap().fade(), base);
            assert_eq!(editor.project().tracks()[0].clips().len(), 2);
            assert!(editor.redo());
            assert_eq!(editor.project(), &after);
        }
    }
}

#[test]
fn a_cut_fade_out_ends_on_its_raised_bottom_handle() {
    let fade = ClipFade::new(48_000, 0, 0, 20_001).unwrap();
    let (editor, clip, _) = overlap(fade, 38_000, 10_000);
    let left = editor.project().clip(clip).unwrap().fade();
    assert_eq!((left.fade_in(), left.fade_out()), (0, 10_001));
    assert_eq!(left.endpoint_floors(), [0, 500]);
    assert!(!left.ramp_is_curved(true));
}

#[test]
fn overlaps_outside_a_ramp_leave_it_alone_and_a_covered_ramp_leaves_nothing() {
    let fade = ClipFade::new(48_000, 0, 6_000, 8_000)
        .unwrap()
        .with_shape(0, 0, 300, -200)
        .unwrap()
        .with_curve_laws([ClipFade::DEFAULT_S_CURVE; 2]);
    let (editor, clip, placed) = overlap(fade, 20_000, 6_000);
    let left = editor.project().clip(clip).unwrap().fade();
    let right = editor.project().tracks()[0]
        .clips()
        .iter()
        .find(|part| part.id() != clip && part.id() != placed)
        .unwrap()
        .fade();
    assert_eq!((left.fade_in(), left.in_curve()), (6_000, 300));
    assert_eq!((left.fade_out(), left.endpoint_floors()), (0, [0, 0]));
    assert_eq!((right.fade_out(), right.out_curve()), (8_000, -200));
    assert_eq!((right.fade_in(), right.endpoint_floors()), (0, [0, 0]));
    let (editor, clip, _) = overlap(fade, 40_000, 8_000);
    let left = editor.project().clip(clip).unwrap().fade();
    assert_eq!((left.fade_in(), left.fade_out()), (6_000, 0));
    assert!(!left.has_endpoint_floors());
}

#[test]
fn automatic_cut_fades_yield_to_a_cropped_fade_unless_it_is_shorter() {
    let fade = ClipFade::new(48_000, 0, 0, 20_000).unwrap();
    let auto_split = |frame| {
        let (mut editor, clip) = imported(48_000, fade);
        let Created::Clip(right) = editor
            .execute(Command::from(crate::ClipCommand::SplitWithAutoFade {
                target: crate::SplitTarget::Clip { clip, frame },
                milliseconds: 5,
            }))
            .unwrap()
        else {
            panic!("split")
        };
        let project = editor.project();
        (
            project.clip(clip).unwrap().fade(),
            project.clip(right).unwrap().fade(),
        )
    };
    // Both parts already follow the authored curve up to the cut.
    let (left, right) = auto_split(38_000);
    assert_eq!((left.fade_out(), left.out_floor()), (10_000, 500));
    assert_eq!((right.fade_in(), right.in_floor()), (10_000, 500));
    // 100 frames into the ramp the level is still nearly full, so the 5 ms
    // fade replaces a sliver that could not protect the cut.
    let (left, _) = auto_split(28_100);
    assert_eq!((left.fade_out(), left.out_floor()), (240, 0));
    assert_eq!(left.curve_laws()[1], ClipFade::DEFAULT_S_CURVE);
}

/// Gain at a timeline frame, through whichever clock the clip's fade uses.
fn timeline_gain(clip: &Clip, tempo: &crate::TempoMap, frame: u64) -> f32 {
    match clip.projected_outer_fade(tempo).unwrap() {
        Some(outer) => outer.gain_at(frame).unwrap(),
        None => clip.retained_fade().gain_at(frame - clip.start()),
    }
}

#[test]
fn overlapping_a_warped_clip_keeps_its_fade_after_a_tempo_change() {
    // Unchanged, retimed throughout, and retimed between the two ramps.
    for (retimed, beat) in [(false, 0), (true, 0), (true, 2)] {
        let fade = ClipFade::new(96_000, 0, 40_000, 40_000)
            .unwrap()
            .with_shape(0, 0, 200, -200)
            .unwrap();
        let (mut editor, clip) = imported(96_000, ClipFade::neutral(96_000).unwrap());
        for command in [
            crate::ClipCommand::SetAudioClipMusical {
                clip,
                enabled: true,
            },
            crate::ClipCommand::SetClipFadeEnvelope { clip, fade },
        ] {
            editor.execute(Command::from(command)).unwrap();
        }
        if retimed {
            editor
                .execute(Command::from(crate::TrackCommand::SetTempoPoint {
                    beat: crate::BeatTime::from_quarters(beat).unwrap(),
                    tempo: crate::Tempo::new(100_000_000).unwrap(),
                }))
                .unwrap();
        }
        let tempo = editor.project().tempo_map().clone();
        let original = editor.project().clip(clip).unwrap().clone();
        assert_eq!(original.duration() > 96_000, retimed);
        let end = original.start() + original.duration();
        for cut in [end / 5, end - end / 5] {
            let (left, right) =
                crate::clip_fade_split::split(&original, cut, crate::ClipId(90), &tempo).unwrap();
            for part in [left, right] {
                let last = part.start() + part.duration() - 1;
                for frame in (part.start()..last).step_by(499).chain([last]) {
                    let expected = timeline_gain(&original, &tempo, frame);
                    let error = (timeline_gain(&part, &tempo, frame) - expected).abs();
                    assert!(
                        error <= 0.003,
                        "retimed {retimed} from beat {beat} cut {cut} at {frame}: {error}"
                    );
                }
            }
        }
    }
}

#[test]
fn every_way_of_placing_audio_over_a_fade_keeps_the_rest_of_it() {
    let fade = ClipFade::new(48_000, 0, 20_000, 20_000)
        .unwrap()
        .with_curve_laws([ClipFade::DEFAULT_S_CURVE; 2]);
    let (base, clip) = imported(48_000, fade);
    let track = base.project().tracks()[0].id();
    let asset = base.project().clip(clip).unwrap().asset();
    let mut project = base.project().clone();
    let Created::Clip(source) = project
        .apply(Command::from(crate::ClipCommand::PlaceClip {
            track,
            asset,
            start: 96_000,
            duration: 12_000,
            source_offset: 0,
            source_length: 12_000,
            looping: false,
        }))
        .unwrap()
    else {
        panic!("place")
    };
    let range = crate::TimeRange::new(vec![track], 96_000, 108_000).unwrap();
    let clipboard = std::sync::Arc::new(project.capture_time_range(&range).unwrap());
    for command in [
        crate::ClipCommand::MoveClip {
            clip: source,
            track,
            start: 38_000,
        },
        crate::ClipCommand::PlaceClip {
            track,
            asset,
            start: 38_000,
            duration: 12_000,
            source_offset: 0,
            source_length: 12_000,
            looping: false,
        },
        crate::ClipCommand::MoveTimeRange {
            range: range.clone(),
            track,
            frame: 38_000,
        },
        crate::ClipCommand::PasteTimeRange {
            clipboard,
            track,
            frame: 38_000,
        },
        crate::ClipCommand::DeleteTimeRange {
            range: crate::TimeRange::new(vec![track], 38_000, 50_000).unwrap(),
        },
    ] {
        let name = format!("{command:?}");
        let name = name.split([' ', '{']).next().unwrap();
        let mut project = project.clone();
        project.apply(Command::from(command)).unwrap();
        let left = project.clip(clip).unwrap();
        assert_eq!(left.duration(), 38_000, "{name}");
        for frame in (0..38_000).step_by(131).chain([37_999]) {
            let error = (gain(left, frame) - fade.gain_at(frame)).abs();
            assert!(error <= 0.016, "{name} at {frame}: {error}");
        }
    }
}
