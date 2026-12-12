use super::*;

#[test]
fn operator_metadata_inventory_covers_panel_and_preserved_legacy_parameters() {
    let mut required_ids = Vec::new();
    for operator in 0..4_u32 {
        let base = operator * 3 + 1;
        required_ids.extend([base, base + 1, base + 2]);
        required_ids.extend(33 + operator * 6..39 + operator * 6);
        required_ids.extend([
            57 + operator,
            62 + operator * 3,
            63 + operator * 3,
            64 + operator * 3,
        ]);
        required_ids.extend([74 + operator, 78 + operator]);
    }
    required_ids.extend([61]);
    required_ids.extend(600..=616);
    // Registered global performance parameters; their panel controls have separate owners.
    required_ids.extend([617, 618, 619, 640, 641, 642, 643]);
    // Registered pitch-envelope controls, including all five destination switches.
    required_ids.extend(650..=670);
    required_ids.extend([671, 674, 676, 677, 678]);
    required_ids.extend(620..=639);
    required_ids.extend(82..=388);
    required_ids.extend(20_001..=20_007);
    required_ids.extend(513..=516);
    for source in 0..4_u32 {
        for target in 0..4_u32 {
            if source != target {
                required_ids.push(12 + source * 4 + target + 1);
            }
        }
        required_ids.push(29 + source);
    }
    required_ids.sort_unstable();
    required_ids.dedup();
    let registered = hex_engine::native_device_catalog_for_class(NativeDeviceClass::Instrument)
        .expect("registered instrument catalog")
        .into_iter()
        .find(|entry| entry.type_id.as_str() == Ok("hex.instrument.operator"))
        .expect("registered Operator descriptor");
    let registered_ids: std::collections::BTreeSet<_> = registered
        .parameters
        .iter()
        .map(|descriptor| descriptor.id.value())
        .collect();
    // The device owns the full catalog. Future parameter families can be
    // registered before their dedicated panel controls are implemented.
    for id in &required_ids {
        assert!(registered_ids.contains(id), "missing Vector parameter {id}");
    }
    assert_eq!(required_ids.len(), 465);
    assert_eq!(required_ids.first(), Some(&1));
    assert_eq!(required_ids.last(), Some(&20_007));
    for diagonal in [13, 18, 23, 28] {
        assert!(!registered_ids.contains(&diagonal));
    }
}

#[test]
fn waveform_previews_cover_the_catalog_and_reject_user_without_a_bank() {
    for choice in (0..23).filter(|choice| *choice != 4) {
        let points = waveform_cycle(choice).expect("builtin preview");
        assert_eq!(points.len(), 256);
        assert!(
            points
                .iter()
                .all(|[x, y]| x.is_finite() && y.is_finite() && (0.0..=1.0).contains(y))
        );
    }
    assert!(waveform_cycle(4).is_err());
    assert!(waveform_cycle(23).is_err());
}
