use super::*;
use hex_project::{AutomationInterpolation::Linear, BeatTime};

fn prepare(times: &[&[u64]], profile: QuantumProfile) -> Result<Program, Invalid> {
    let mut lanes = Vec::new();
    let mut parameters = Vec::new();
    for (i, beats) in times.iter().enumerate() {
        let id = i as u32;
        lanes.push(lane(
            id,
            beats
                .iter()
                .enumerate()
                .map(|(index, &beat)| {
                    point(
                        BeatTime::from_quarters(beat).unwrap(),
                        if index % 2 == 0 { 0.25 } else { 0.75 },
                        Linear,
                    )
                })
                .collect(),
        ));
        parameters.push(ParameterCapability {
            id,
            steps: 0,
            normalized_base_bits: 0,
        });
    }
    Program::prepare(&lanes, CLASS, &parameters, &tempo(), profile).map(Option::unwrap)
}

#[test]
fn staggered_vst3_lanes_keep_the_sixth_ramp_and_shared_beat_jumps() {
    // Five envelopes with jumps, and a sixth lane changing from a hold
    // to a ramp. Their densest corners do not share one quantum.
    let times: [&[u64]; 6] = [
        &[1, 2, 6, 6, 8],
        &[6, 6, 8],
        &[5, 6, 6],
        &[2, 3, 3, 4],
        &[4, 4, 7],
        &[1, 8],
    ];
    let profile = QuantumProfile::for_arrangement_instrument(128, None);
    let program = prepare(&times, profile).expect("sixth sparse vst3 lane");
    let corner = tempo()
        .beat_to_frame(BeatTime::from_quarters(6).unwrap())
        .unwrap();
    let cuts = [8, 24, 40, 56, 72, 88, 104];
    let origins = std::array::from_fn::<_, 128, _>(|i| Some(corner - 32 + (i % 64) as u64));
    let points = render(&program, &origins, &cuts);
    for id in [0, 1, 2, 3, 4, 5] {
        let expected = render(&prepare(&[times[id]], profile).unwrap(), &origins, &cuts);
        let at = |p: &ForeignParameterPoint| (p.frame, p.normalized);
        let actual: Vec<_> = points
            .iter()
            .filter(|p| p.id == id as u32)
            .map(at)
            .collect();
        if id == 3 {
            // Held beyond the last point, including both sides of the wrap.
            assert!(!actual.is_empty() && actual.iter().all(|p| p.1 == 0.75));
        } else {
            assert_eq!(actual, expected.iter().map(at).collect::<Vec<_>>());
        }
    }
}

#[test]
fn staggered_vst3_lanes_share_one_queue_with_room_for_one_moving_lane() {
    // One active ramp needs 16 endpoints and one possible interior corner.
    let width = MAX_POINTS - 16;
    let beats: Vec<_> = (0..width as u64).map(|i| [3 * i + 1, 3 * i + 2]).collect();
    let times: Vec<_> = beats.iter().map(|pair| pair.as_slice()).collect();
    let program = prepare(&times, QuantumProfile::arrangement(128, None)).unwrap();
    let cuts = [16, 32, 48, 64, 80, 96, 112];
    let origin = tempo()
        .beat_to_frame(BeatTime::from_quarters(beats[20][0]).unwrap())
        .unwrap();
    let origins = std::array::from_fn::<_, 128, _>(|i| Some(origin + i as u64));
    let points = render(&program, &origins, &cuts);
    for id in 0..width {
        let values: Vec<_> = points.iter().filter(|p| p.id == id as u32).collect();
        if id == 20 {
            assert_eq!(values.len(), 16);
            assert!(values.windows(2).all(|p| p[0].normalized < p[1].normalized));
        } else {
            assert_eq!(values.len(), 1);
            assert_eq!(values[0].normalized, if id < 20 { 0.75 } else { 0.25 });
        }
    }
    // An SDK gap while the Arrangement clock advances does not start
    // another traversal. The active ramp resumes at the correct value.
    let mut gapped = origins;
    gapped[24..32].fill(None);
    gapped[80..96].fill(None);
    let points = render(&program, &gapped, &cuts);
    assert!(
        points
            .iter()
            .all(|p| gapped[usize::from(p.frame)].is_some())
    );
    assert!(
        points
            .iter()
            .any(|p| p.frame == 96 && p.id == 20 && p.normalized > 0.25)
    );
}

#[test]
fn staggered_vst3_lanes_recheck_overlap_when_a_preview_moves() {
    use hex_lattice::foreign::ForeignAutomationProgram;
    let profile = QuantumProfile::for_arrangement_instrument(128, None);
    // Each ramp can cost 18 endpoints and two interior corners.
    const LAST: usize = MAX_POINTS / 20;
    let mut times: [&[u64]; LAST + 1] = [&[1, 2]; LAST + 1];
    times[LAST] = &[4, 5];
    let program = prepare(&times, profile).unwrap();
    let mut shifted = program.lanes[LAST].knots.clone();
    shifted[0].frame += 1;
    assert!(program.prepare_curve(LAST as u32, &shifted).is_some());
    // Each lane still has two widely spaced corners, but all lanes
    // moving at once would exceed the admitted wrap and cut budget.
    assert!(
        program
            .prepare_curve(LAST as u32, &program.lanes[0].knots)
            .is_none()
    );
}

#[test]
fn overlapping_vst3_ramps_use_the_actual_worker_payload() {
    let profile = QuantumProfile::for_arrangement_instrument(128, None);
    let lanes = [&[1, 2][..]; 16];
    prepare(&lanes[..7], profile).expect("seventh simultaneous ramp");
    let program = prepare(&lanes, profile).expect("simultaneous ramps across a wrap");
    let origins = std::array::from_fn::<_, 128, _>(|i| Some(5000 + (i % 64) as u64));
    let cuts = [8, 24, 40, 56, 72, 88, 104];
    let points = render(&program, &origins, &cuts);
    let reference = render(&prepare(&lanes[..1], profile).unwrap(), &origins, &cuts);
    assert_eq!(reference.len(), 18);
    for id in 0..16 {
        let at = |p: &ForeignParameterPoint| (p.frame, p.normalized);
        assert!(
            points
                .iter()
                .filter(|p| p.id == id)
                .map(at)
                .eq(reference.iter().map(at))
        );
    }
}
