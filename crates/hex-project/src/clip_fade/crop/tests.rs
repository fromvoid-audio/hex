use super::*;

const LENGTH: u64 = 48_000;

fn fade_out(curve: i16, position: u16, floor: u16, law: FadeCurveLaw) -> ClipFade {
    ClipFade::new(2 * LENGTH, 0, 0, LENGTH)
        .unwrap()
        .with_shape(0, 0, 0, curve)
        .unwrap()
        .with_curve_positions(500, position)
        .unwrap()
        .with_endpoint_floors(0, floor)
        .unwrap()
        .with_curve_laws([FadeCurveLaw::Linear, law])
}

/// The same ramp as a fade in, so frame `f` mirrors `span - 1 - f`.
fn mirrored(fade: ClipFade) -> ClipFade {
    ClipFade::new(fade.span, 0, fade.fade_out, fade.fade_in)
        .unwrap()
        .with_shape(0, 0, fade.out_curve, fade.in_curve)
        .unwrap()
        .with_curve_positions(1000 - fade.out_position, 1000 - fade.in_position)
        .unwrap()
        .with_endpoint_floors(fade.out_floor, fade.in_floor)
        .unwrap()
        .with_curve_laws([fade.laws[1], fade.laws[0]])
}

/// Largest gain difference, and the difference at the two new edges.
fn error(original: ClipFade, start: u64, end: u64) -> (f32, f32) {
    let part = original.crop_to_corners(start, end).unwrap();
    assert_eq!((part.span, part.offset), (end - start, 0));
    let last = end - start - 1;
    let at = |frame: u64| (part.gain_at(frame) - original.gain_at(start + frame)).abs();
    let worst = (0..=600)
        .map(|index| at(last * index / 600))
        .fold(0.0, f32::max);
    (worst, at(0).max(at(last)))
}

/// Measured bounds, as a fraction of unity gain. Each shape is cut at eight
/// points: the part above, the part below, and parts between two cuts, in both
/// directions. New edges always land on the original level.
#[test]
fn crops_stay_within_their_measured_distance_from_the_original() {
    use FadeCurveLaw::{Linear, SmoothStep};
    for (name, fade, bound) in [
        ("linear", fade_out(0, 500, 0, Linear), 0.0006),
        ("raised linear", fade_out(0, 500, 300, Linear), 0.0006),
        ("bent down", fade_out(500, 500, 0, Linear), 0.002),
        ("bent up", fade_out(-500, 500, 0, Linear), 0.002),
        ("steepest bend", fade_out(1000, 500, 0, Linear), 0.01),
        ("s curve", fade_out(0, 500, 0, SmoothStep), 0.016),
        ("raised s curve", fade_out(0, 500, 400, SmoothStep), 0.01),
        ("s bent down", fade_out(500, 500, 0, SmoothStep), 0.025),
        ("s bent up", fade_out(-500, 500, 0, SmoothStep), 0.025),
        ("s moved early", fade_out(0, 250, 0, SmoothStep), 0.025),
        ("s moved late", fade_out(0, 750, 0, SmoothStep), 0.025),
        ("moved far early", fade_out(0, 100, 0, Linear), 0.025),
        ("moved far late", fade_out(500, 900, 0, SmoothStep), 0.025),
    ] {
        let cuts = [1, 3, 6, 9, 12, 15, 18, 19].map(|step| LENGTH + LENGTH * step / 20);
        let mut intervals = Vec::new();
        for (index, &cut) in cuts.iter().enumerate() {
            intervals.extend([(0, cut), (cut, 2 * LENGTH)]);
            intervals.extend(cuts[index + 1..].iter().map(|&end| (cut, end)));
        }
        for (start, end) in intervals {
            let span = 2 * LENGTH;
            for (worst, edge) in [
                error(fade, start, end),
                error(mirrored(fade), span - end, span - start),
            ] {
                assert!(worst <= bound, "{name} {start}..{end}: {worst}");
                assert!(edge <= 0.001, "{name} {start}..{end} edge: {edge}");
            }
        }
    }
}

#[test]
fn cutting_a_cropped_part_again_stays_on_the_original_curve() {
    for (law, bound) in [
        (FadeCurveLaw::Linear, 0.003),
        (FadeCurveLaw::SmoothStep, 0.03),
    ] {
        let original = fade_out(0, 500, 0, law);
        let mut part = original
            .crop_to_corners(LENGTH + 4_800, 2 * LENGTH)
            .unwrap();
        let mut start = LENGTH + 4_800;
        for cut in [9_600, 9_600, 9_600] {
            part = part.crop_to_corners(cut, part.span).unwrap();
            start += cut;
            for frame in (0..part.span).step_by(97) {
                let error = (part.gain_at(frame) - original.gain_at(start + frame)).abs();
                assert!(error <= bound, "{law:?} from {start}+{frame}: {error}");
            }
        }
    }
}

#[test]
fn whole_ramps_are_copied_and_single_frames_keep_their_level() {
    let fade = ClipFade::new(1_000, 0, 200, 300)
        .unwrap()
        .with_shape(0, 0, 150, -250)
        .unwrap()
        .with_curve_positions(400, 650)
        .unwrap()
        .with_endpoint_floors(100, 200)
        .unwrap()
        .with_curve_laws([ClipFade::DEFAULT_S_CURVE; 2]);
    assert_eq!(fade.crop_to_corners(0, 1_000).unwrap(), fade);
    let body = fade.crop_to_corners(200, 700).unwrap();
    assert_eq!(body, ClipFade::neutral(500).unwrap());
    // The ramp's unity sample alone needs no fade.
    assert!(fade.crop_to_corners(199, 700).unwrap().is_neutral());
    let sample = fade.crop_to_corners(850, 851).unwrap();
    assert!((sample.gain_at(0) - fade.gain_at(850)).abs() <= 0.0006);
    // A raised handle without a ramp survives only on the edge that owns it.
    let level = ClipFade::neutral(100)
        .unwrap()
        .with_endpoint_floors(250, 0)
        .unwrap();
    assert_eq!(level.crop_to_corners(0, 60).unwrap().in_floor(), 250);
    assert!(level.crop_to_corners(60, 100).unwrap().is_neutral());
    for (start, end) in [(10, 10), (20, 10), (0, 1_001)] {
        assert!(fade.crop_to_corners(start, end).is_err());
    }
}
