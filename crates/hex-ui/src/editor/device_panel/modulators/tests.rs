//! Modulator panel pure unit tests.
use super::*;
use hex_project::{Command, Created, Editor, Project};

#[test]
fn enabling_a_route_that_closes_a_cycle_preserves_the_existing_bank() {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Device(device) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: hex_engine::default_native_device_state(
                    hex_devices::utility::UTILITY_TYPE_ID,
                )
                .unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("utility fixture");
    };
    for _ in 0..2 {
        let modulation = apply(editor.project(), device, Edit::Add(SourceKind::Macro)).unwrap();
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceModulation { device, modulation },
            ))
            .unwrap();
    }
    let bank = editor.project().device(device).unwrap().modulation();
    let [first, second] = [bank.sources()[0].id, bank.sources()[1].id];
    let mapped = apply(
        editor.project(),
        device,
        Edit::Map(
            MappingOutput::main(first),
            MappingTarget::Macro(second),
            DEFAULT_MAPPING_DEPTH,
        ),
    )
    .unwrap();
    let mut routes = mapped.routes().to_vec();
    let id = ModulationRouteId::new(editor.project().next_identity() + 1).unwrap();
    routes.push(DeviceModulationRoute {
        id,
        source: second,
        destination: macro_destination(first),
        enabled: false,
        ..routes[0]
    });
    let modulation = DeviceModulation::new(mapped.sources().to_vec(), routes).unwrap();
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceModulation {
                device,
                modulation: modulation.clone(),
            },
        ))
        .unwrap();

    assert_eq!(
        apply(editor.project(), device, Edit::ToggleRoute(id)),
        Err(Invalid("modulation routes form a cycle")),
    );
    assert_eq!(
        editor.project().device(device).unwrap().modulation(),
        &modulation
    );
}

#[test]
fn added_sources_receive_distinct_canonical_colors_and_effective_feedback_matches_range_law() {
    use hex_devices::utility::parameter::GAIN;
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Device(device) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state: hex_engine::default_native_device_state(
                    hex_devices::utility::UTILITY_TYPE_ID,
                )
                .unwrap(),
            },
        ))
        .unwrap()
    else {
        panic!("utility fixture");
    };

    for kind in [SourceKind::Macro, SourceKind::Lfo, SourceKind::Button] {
        let modulation = apply(editor.project(), device, Edit::Add(kind)).unwrap();
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceModulation { device, modulation },
            ))
            .unwrap();
    }
    let sources = editor
        .project()
        .device(device)
        .unwrap()
        .modulation()
        .sources()
        .to_vec();
    assert_eq!(sources.len(), 3);
    assert_ne!(sources[0].color, sources[1].color);
    assert_ne!(sources[1].color, sources[2].color);

    // Raise macro value to 0.50 and map to GAIN with depth +0.40 => static_delta = +0.20.
    for _ in 0..10 {
        let modulation = apply(
            editor.project(),
            device,
            Edit::MacroValue(sources[0].id, 0.05),
        )
        .unwrap();
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceModulation { device, modulation },
            ))
            .unwrap();
    }
    let mapped = apply(
        editor.project(),
        device,
        Edit::Map(
            MappingOutput::main(sources[0].id),
            MappingTarget::Device(GAIN),
            0.4,
        ),
    )
    .unwrap();
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceModulation {
                device,
                modulation: mapped,
            },
        ))
        .unwrap();
    let active_theme = theme::ActiveTheme::default();
    let bank = editor.project().device(device).unwrap().modulation();
    let eff = reach(
        active_theme,
        bank,
        DeviceAutomationTarget::Parameter(GAIN),
        None,
        None,
        None,
    )
    .expect("macro effective feedback");
    assert!(
        (eff.static_delta - 0.2).abs() < 1e-5,
        "got {}",
        eff.static_delta
    );
    assert_eq!((eff.low, eff.high), (0.0, 0.4));
    assert_eq!(
        eff.color,
        theme::element_colors(active_theme, sources[0].color).accent
    );

    // Also map LFO with -0.30 depth => bipolar reach ±0.30, static_delta preserved.
    let mapped_lfo = apply(
        editor.project(),
        device,
        Edit::Map(
            MappingOutput::main(sources[1].id),
            MappingTarget::Device(GAIN),
            -0.3,
        ),
    )
    .unwrap();
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceModulation {
                device,
                modulation: mapped_lfo,
            },
        ))
        .unwrap();
    let bank = editor.project().device(device).unwrap().modulation();
    let eff = reach(
        active_theme,
        bank,
        DeviceAutomationTarget::Parameter(GAIN),
        None,
        None,
        None,
    )
    .expect("combined effective feedback");
    assert!((eff.static_delta - 0.2).abs() < 1e-5);
    assert_eq!(eff.low, -0.3);
    assert!((eff.high - 0.7).abs() < 1e-5);
    let focused = reach(
        active_theme,
        bank,
        DeviceAutomationTarget::Parameter(GAIN),
        None,
        None,
        Some(MappingOutput::main(sources[1].id)),
    )
    .unwrap();
    assert_eq!((focused.low, focused.high), (-0.3, 0.3));
    assert_eq!(
        focused.color,
        theme::element_colors(active_theme, sources[1].color).accent
    );

    // With no new edit, a negative-depth LFO moves the target in the
    // opposite direction. Include the macro, then clamp the combined result.
    let target = live::Signal::Target(DeviceAutomationTarget::Parameter(GAIN), 0.6, None);
    let at = |lfo| {
        target.position(bank, None, |id, _| {
            if id == sources[0].id { Some(0.5) } else { lfo }
        })
    };
    assert_eq!(at(None), None);
    assert!((at(Some(1.0)).unwrap() - 0.5).abs() < 1e-5);
    assert_eq!(at(Some(-1.0)), Some(1.0));
    let source = live::Signal::Source(sources[1].id);
    assert_eq!(source.position(bank, None, |_, _| Some(-1.0)), Some(0.0));
    assert_eq!(source.position(bank, None, |_, _| Some(1.0)), Some(1.0));

    // Disabling both sources clears effective modulation feedback.
    for source_id in [sources[0].id, sources[1].id] {
        let modulation = apply(editor.project(), device, Edit::ToggleSource(source_id)).unwrap();
        editor
            .execute(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceModulation { device, modulation },
            ))
            .unwrap();
    }
    let bank = editor.project().device(device).unwrap().modulation();
    assert!(
        reach(
            active_theme,
            bank,
            DeviceAutomationTarget::Parameter(GAIN),
            None,
            None,
            None
        )
        .is_none()
    );
}
