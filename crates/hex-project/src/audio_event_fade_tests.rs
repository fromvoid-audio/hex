use super::*;
use crate::{AudioEventEdit, AudioEvents};

fn shaped() -> AudioEventFade {
    AudioEventFade::new(
        0,
        ClipFade::new(128, 0, 8, 16)
            .unwrap()
            .with_shape(2, 4, -300, 400)
            .unwrap()
            .with_curve_positions(250, 700)
            .unwrap(),
    )
    .unwrap()
}
#[test]
fn unchanged_trim_keeps_the_retained_fade_after_splitting() {
    let events = AudioEvents::identity(128)
        .edited(
            AudioEventEdit::SetFade {
                event: 1,
                fade: Some(shaped()),
            },
            128,
        )
        .unwrap()
        .edited(AudioEventEdit::Split { at: 64 }, 128)
        .unwrap();
    for event in &events.events {
        let operation = AudioEventEdit::Trim {
            event: event.id,
            start: event.start,
            end: event.end,
        };
        assert_eq!(
            events.edited(operation, 128).unwrap(),
            events,
            "unchanged trim moved the fade in its source"
        );
    }
}

#[test]
fn split_carve_copy_and_trim_anchor_event_fades_to_event_corners() {
    let fade = AudioEventFade::new(
        0,
        ClipFade::new(128, 0, 8, 16)
            .unwrap()
            .with_shape(0, 0, -300, 400)
            .unwrap()
            .with_curve_positions(250, 700)
            .unwrap()
            .with_endpoint_floors(150, 250)
            .unwrap()
            .with_curve_laws([crate::FadeCurveLaw::SmoothStep, crate::FadeCurveLaw::Linear]),
    )
    .unwrap();
    let faded = AudioEvents::identity(128)
        .edited(
            AudioEventEdit::SetFade {
                event: 1,
                fade: Some(fade),
            },
            128,
        )
        .unwrap();
    let split = faded.edited(AudioEventEdit::Split { at: 64 }, 128).unwrap();
    assert_eq!(split.events.len(), 2);
    let left_fade = split.events[0].fade.unwrap();
    assert_eq!(left_fade.source_start(), 0);
    assert_eq!(
        (
            left_fade.shape().span(),
            left_fade.shape().in_start(),
            left_fade.shape().out_end_offset(),
            left_fade.shape().fade_in(),
            left_fade.shape().fade_out(),
            left_fade.shape().in_curve(),
            left_fade.shape().out_curve(),
            left_fade.shape().in_position(),
            left_fade.shape().out_position(),
            left_fade.shape().endpoint_floors(),
            left_fade.shape().curve_laws(),
        ),
        (
            64,
            0,
            0,
            8,
            0,
            -300,
            0,
            250,
            500,
            [150, 0],
            [crate::FadeCurveLaw::SmoothStep, crate::FadeCurveLaw::Linear],
        )
    );
    let right_fade = split.events[1].fade.unwrap();
    assert_eq!(right_fade.source_start(), 64);
    assert_eq!(
        (
            right_fade.shape().span(),
            right_fade.shape().in_start(),
            right_fade.shape().out_end_offset(),
            right_fade.shape().fade_in(),
            right_fade.shape().fade_out(),
            right_fade.shape().in_curve(),
            right_fade.shape().out_curve(),
            right_fade.shape().in_position(),
            right_fade.shape().out_position(),
            right_fade.shape().endpoint_floors(),
            right_fade.shape().curve_laws(),
        ),
        (
            64,
            0,
            0,
            0,
            16,
            0,
            400,
            500,
            700,
            [0, 250],
            [crate::FadeCurveLaw::Linear, crate::FadeCurveLaw::Linear],
        )
    );

    // Copying a cropped subrange neutralizes newly cut edges while preserving uncut outer ramps.
    let copy = split.copy_range(32, 96);
    assert_eq!(copy.len(), 2);
    assert_eq!(
        copy.iter().map(|e| e.source_start).collect::<Vec<_>>(),
        [32, 64]
    );
    assert!(copy.iter().all(|e| e.fade.is_none()));

    // Moving a whole event keeps its corner-anchored source envelope intact.
    let moved = split
        .edited(AudioEventEdit::Move { event: 2, start: 0 }, 128)
        .unwrap();
    assert_eq!(moved.events.len(), 1);
    assert_eq!(moved.events[0].source_start, 64);
    assert_eq!(moved.events[0].fade, Some(right_fade));

    // Explicit trim reanchors strictly to the trimmed event's corners.
    let trimmed = moved
        .edited(
            AudioEventEdit::Trim {
                event: 2,
                start: 8,
                end: 60,
            },
            128,
        )
        .unwrap();
    let actual = trimmed.events[0].fade.unwrap();
    assert_eq!(actual.source_start(), 72);
    assert_eq!(
        (
            actual.shape().span(),
            actual.shape().in_start(),
            actual.shape().out_end_offset(),
            actual.shape().fade_in(),
            actual.shape().fade_out(),
            actual.shape().out_curve(),
            actual.shape().out_position(),
            actual.shape().endpoint_floors(),
        ),
        (52, 0, 0, 0, 16, 400, 700, [0, 250])
    );
}

#[test]
fn splitting_inside_fades_always_ends_ramps_at_event_bottom_corners() {
    let assert_corner_anchored = |events: &AudioEvents| {
        for event in &events.events {
            if let Some(fade) = event.fade {
                let shape = fade.shape();
                assert_eq!(fade.source_start(), event.source_start);
                assert_eq!(shape.span(), event.length());
                assert_eq!(shape.offset(), 0);
                assert_eq!(shape.in_start(), 0);
                assert_eq!(shape.out_end_offset(), 0);
                if shape.fade_in() > 1 {
                    let expected = f32::from(shape.in_floor()) / 1000.0;
                    assert!((shape.gain_at(0) - expected).abs() < 1e-6);
                }
                if shape.fade_out() > 0 {
                    let expected = f32::from(shape.out_floor()) / 1000.0;
                    assert!((shape.gain_at(shape.span() - 1) - expected).abs() < 1e-6);
                }
            }
        }
    };

    // Splitting inside a fade-out leaves the left cut edge neutral and clamps
    // the right part's fade-out so it ends cleanly at the right bottom corner.
    let fade_out_only = AudioEventFade::new(
        0,
        ClipFade::new(128, 0, 0, 64)
            .unwrap()
            .with_shape(0, 0, 0, -250)
            .unwrap()
            .with_curve_positions(500, 650)
            .unwrap()
            .with_curve_laws([crate::FadeCurveLaw::Linear, crate::FadeCurveLaw::SmoothStep]),
    )
    .unwrap();
    let base = AudioEvents::identity(128)
        .edited(
            AudioEventEdit::SetFade {
                event: 1,
                fade: Some(fade_out_only),
            },
            128,
        )
        .unwrap();
    let split = base.edited(AudioEventEdit::Split { at: 96 }, 128).unwrap();
    assert_corner_anchored(&split);
    assert_eq!(split.events[0].fade, None);
    let right = split.events[1].fade.unwrap();
    assert_eq!(right.source_start(), 96);
    assert_eq!(right.shape().span(), 32);
    assert_eq!((right.shape().fade_in(), right.shape().fade_out()), (0, 32));
    assert_eq!(right.shape().out_curve(), -250);
    assert_eq!(right.shape().out_position(), 650);
    assert_eq!(
        right.shape().curve_laws(),
        [crate::FadeCurveLaw::Linear, crate::FadeCurveLaw::SmoothStep]
    );
    assert_eq!(right.shape().gain_at(0), 1.0);
    assert_eq!(right.shape().gain_at(31), 0.0);

    // Repeated splits inside the clamped fade-out keep every part corner-anchored.
    let split_again = split
        .edited(AudioEventEdit::Split { at: 112 }, 128)
        .unwrap();
    assert_corner_anchored(&split_again);
    assert_eq!(split_again.events[0].fade, None);
    assert_eq!(split_again.events[1].fade, None);
    assert_eq!(split_again.events[2].fade.unwrap().shape().fade_out(), 16);

    // Splitting inside a fade-in clamps the left part to its bottom-left corner
    // and leaves the right cut edge neutral.
    let fade_in_only = AudioEventFade::new(
        0,
        ClipFade::new(128, 0, 64, 0)
            .unwrap()
            .with_shape(0, 0, 350, 0)
            .unwrap()
            .with_curve_laws([crate::FadeCurveLaw::SmoothStep, crate::FadeCurveLaw::Linear]),
    )
    .unwrap();
    let split_in = AudioEvents::identity(128)
        .edited(
            AudioEventEdit::SetFade {
                event: 1,
                fade: Some(fade_in_only),
            },
            128,
        )
        .unwrap()
        .edited(AudioEventEdit::Split { at: 24 }, 128)
        .unwrap();
    assert_corner_anchored(&split_in);
    let left = split_in.events[0].fade.unwrap();
    assert_eq!(left.source_start(), 0);
    assert_eq!(left.shape().span(), 24);
    assert_eq!((left.shape().fade_in(), left.shape().fade_out()), (24, 0));
    assert_eq!(left.shape().gain_at(0), 0.0);
    assert_eq!(left.shape().gain_at(23), 1.0);
    assert_eq!(split_in.events[1].fade, None);

    // SplitRange, SetRangeActive, Delete (carve), and overlapping fades stay corner-anchored.
    let overlapping = AudioEventFade::new(
        0,
        ClipFade::new(128, 0, 90, 90)
            .unwrap()
            .with_curve_laws([crate::FadeCurveLaw::SmoothStep; 2]),
    )
    .unwrap();
    let both = AudioEvents::identity(128)
        .edited(
            AudioEventEdit::SetFade {
                event: 1,
                fade: Some(overlapping),
            },
            128,
        )
        .unwrap();
    let ranged = both
        .edited(AudioEventEdit::SplitRange { start: 30, end: 98 }, 128)
        .unwrap();
    assert_corner_anchored(&ranged);
    assert_eq!(ranged.events[0].fade.unwrap().shape().fade_in(), 30);
    assert_eq!(ranged.events[0].fade.unwrap().shape().fade_out(), 0);
    assert_eq!(ranged.events[1].fade, None);
    assert_eq!(ranged.events[2].fade.unwrap().shape().fade_in(), 0);
    assert_eq!(ranged.events[2].fade.unwrap().shape().fade_out(), 30);

    let carved = both
        .edited(AudioEventEdit::Delete { start: 30, end: 98 }, 128)
        .unwrap();
    assert_corner_anchored(&carved);
    assert_eq!(carved.events[0].fade.unwrap().shape().fade_in(), 30);
    assert_eq!(carved.events[0].fade.unwrap().shape().fade_out(), 0);
    assert_eq!(carved.events[1].fade.unwrap().shape().fade_in(), 0);
    assert_eq!(carved.events[1].fade.unwrap().shape().fade_out(), 30);

    let toggled = both
        .edited(
            AudioEventEdit::SetRangeActive {
                start: 30,
                end: 98,
                active: false,
            },
            128,
        )
        .unwrap();
    assert_corner_anchored(&toggled);
    assert_eq!(toggled.events[1].fade, None);

    // Splitting a legacy unanchored fade whose ramps lie outside the event must
    // not invent phantom floors or carry out-of-window ramps.
    let legacy_fade = AudioEventFade::new(
        0,
        ClipFade::new(128, 0, 16, 16)
            .unwrap()
            .with_endpoint_floors(300, 400)
            .unwrap(),
    )
    .unwrap();
    let legacy = AudioEvents {
        sources: Vec::new(),
        warp_sources: Vec::new(),
        next_id: 2,
        events: vec![crate::AudioEvent {
            active: true,
            gain: crate::ClipGain::UNITY,
            source: 0,
            id: 1,
            start: 32,
            end: 96,
            source_start: 32,
            fade: Some(legacy_fade),
        }],
    };
    let legacy_split = legacy
        .edited(AudioEventEdit::Split { at: 64 }, 128)
        .unwrap();
    assert_corner_anchored(&legacy_split);
    assert_eq!(legacy_split.events[0].fade, None);
    assert_eq!(legacy_split.events[1].fade, None);
}
#[test]
fn foreign_stale_overflow_and_uncropped_fade_domains_refuse_atomically() {
    let original = AudioEvents::identity(128);
    let invalid = AudioEventFade::new(32, ClipFade::new(64, 0, 8, 8).unwrap()).unwrap();
    for (event, fade) in [(1, Some(invalid)), (7, Some(shaped())), (7, None)] {
        assert!(
            original
                .edited(AudioEventEdit::SetFade { event, fade }, 128)
                .is_err()
        );
        assert_eq!(original, AudioEvents::identity(128));
    }
    assert!(AudioEventFade::new(u64::MAX, ClipFade::neutral(1).unwrap()).is_err());
    assert!(AudioEventFade::new(0, ClipFade::new(8, 1, 2, 2).unwrap()).is_err());
    assert_eq!(
        original
            .edited(
                AudioEventEdit::SetFade {
                    event: 1,
                    fade: Some(AudioEventFade::new(0, ClipFade::neutral(128).unwrap()).unwrap())
                },
                128
            )
            .unwrap(),
        original
    );
}
#[test]
fn source_clock_projection_maps_every_knot_and_keeps_both_shape_coordinates() {
    let fade = AudioEventFade::new(
        8,
        ClipFade::new(32, 0, 6, 10)
            .unwrap()
            .with_shape(2, 4, 123, -456)
            .unwrap()
            .with_curve_positions(321, 654)
            .unwrap(),
    )
    .unwrap();
    let projected = fade
        .reproject(|at| Ok(if at < 20 { at * 2 } else { 40 + (at - 20) * 3 }))
        .unwrap();
    assert_eq!(
        projected,
        AudioEventFade::new(
            16,
            ClipFade::new(84, 0, 12, 30)
                .unwrap()
                .with_shape(4, 12, 123, -456)
                .unwrap()
                .with_curve_positions(321, 654)
                .unwrap()
        )
        .unwrap()
    );
    assert!(fade.reproject(|_| Ok(0)).is_err());
    let scaled = fade.reproject(|at| Ok(at * 3)).unwrap();
    assert_eq!(scaled.reproject(|at| Ok(at / 3)).unwrap(), fade);
}

#[test]
fn lower_handles_keep_active_upper_knots_in_source_time() {
    let mut events = AudioEvents::identity(128);
    events.events[0].fade =
        Some(AudioEventFade::new(0, ClipFade::new(128, 0, 8, 16).unwrap()).unwrap());
    for (start, end) in [(3, 128), (3, 120), (0, 120), (0, 128)] {
        events = events
            .edited(
                AudioEventEdit::TrimFade {
                    event: 1,
                    start,
                    end,
                },
                128,
            )
            .unwrap();
        let event = events.events[0];
        let shape = event.fade.unwrap().shape();
        assert_eq!((event.start, event.end), (start, end));
        assert_eq!((start + shape.fade_in(), end - shape.fade_out()), (8, 112));
    }
}
