//! A browser insertion between two nested effects must keep their parent intact.
use super::*;

#[test]
#[ignore = "requires explicit source-bound SDK receipts"]
fn hosted_effect_between_nested_siblings_reaches_the_audio_graph() {
    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_plugins(
        host(),
        Some(EffectPresentation {
            input_frames: 0,
            output_frames: 512,
        }),
    );
    assert!(h.next().error.is_none());
    let (initial, _) = h.applied(0);
    let imported = h.run(Request::Import(files.wav(48_000, 8192)));
    let track = imported.state.project.tracks()[0].id();
    let (mut applied, _) = h.applied(initial);
    let mut add = |parent| {
        let state = hex_engine::default_native_device_state(hex_engine::DeviceTypeId::from_static(
            "hex.utility",
        ))
        .unwrap();
        let command = match parent {
            None => hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state,
            },
            Some(parent) => hex_project::DeviceCommand::InsertNestedDevice { parent, state },
        };
        let event = h.run(Request::Edit(Command::from(command)));
        applied = h.applied(applied).0;
        let Some(Created::Device(id)) = event.created else {
            panic!("expected built-in effect")
        };
        (id, event.state)
    };
    let (parent, _) = add(None);
    let (first, _) = add(Some(parent));
    let (last, state) = add(Some(parent));
    let mut input = request(&state, PluginEffectDestination::Track(track));
    input.before = Some(last);
    h.service
        .submit(Request::InsertPluginEffect(input))
        .unwrap();
    let inserted = terminal(&mut h);
    assert!(inserted.error.is_none(), "{:?}", inserted.error);
    assert!(inserted.plugin_effect_complete[0].accepted);
    let Some(Created::Device(effect)) = inserted.created else {
        panic!("expected hosted effect")
    };
    h.applied(applied);
    let devices = inserted.state.project.track(track).unwrap().devices();
    assert_eq!(
        devices
            .iter()
            .map(|d| (d.id(), d.parent()))
            .collect::<Vec<_>>(),
        [
            (parent, None),
            (first, Some(parent)),
            (effect, Some(parent)),
            (last, Some(parent)),
        ]
    );
}
