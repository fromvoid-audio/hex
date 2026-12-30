use super::super::*;

#[test]
fn vector_voice_routes_match_independent_notes_across_onsets_releases_and_clock_changes() {
    let patch = OPERATOR_METADATA
        .patch_parameter(
            &OPERATOR_METADATA.default_state().unwrap(),
            parameter::ALGORITHM,
            ParameterValue::Choice(11),
        )
        .unwrap();
    for id in [
        parameter::oscillator_level(1),
        parameter::oscillator_ratio(1),
        parameter::fine_offset(1),
        parameter::feedback(1),
    ] {
        assert!(supports_voice_modulation(id));
        crate::voice_modulation_tests::assert_independent_notes(&OPERATOR_METADATA, &patch, id);
    }
}

#[test]
fn every_operator_has_four_voice_controls_and_shared_targets_stay_shared() {
    let mut controls = Vec::new();
    for op in 1..=4 {
        controls.extend([
            parameter::oscillator_ratio(op),
            parameter::oscillator_level(op),
            parameter::fine_offset(op),
            parameter::feedback(op),
        ]);
    }
    for id in super::TARGET_IDS {
        assert_eq!(
            supports_voice_modulation(id),
            controls.contains(&id),
            "{id:?}"
        );
    }
}
