//! A monitored plug-in chain can still change while its timeline is paused.
use super::*;
use hex_session::service::TrackCatalogPlacement;

#[test]
#[ignore = "requires explicit source-bound SDK receipts"]
fn insert_eq_before_the_limiter_without_stopping_or_replacing_the_effect() {
    const CHILD: &str = "HEX_DESKTOP_PAUSED_EQ_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let name = std::thread::current().name().unwrap().to_owned();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--ignored", "--nocapture"])
            .env(CHILD, "1")
            .env("HEX_ORIGINAL_INSTANCE_VARIANT", "127")
            .env("HEX_ORIGINAL_TAIL_INSTANCE_VARIANT", "92")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        return;
    }
    let _native = native_fixture();
    let mut h = ResidentHarness::with_plugins(
        host(),
        Some(EffectPresentation {
            input_frames: 0,
            output_frames: 512,
        }),
    );
    assert!(h.next().error.is_none());
    let (applied, _) = h.applied(0);
    let (instrument, applied) =
        super::super::unlaned_effect_commit::insert_instrument_phrase(&mut h, applied);
    let track = instrument.state.project.tracks()[0].id();
    let mut fx = request(&instrument.state, PluginEffectDestination::Track(track));
    fx.selection = signed_effect_selection("tail").into();
    h.run(Request::InsertPluginEffect(fx));
    let event = terminal(&mut h);
    assert!(event.error.is_none(), "{:?}", event.error);
    let hosted = event.state.project.track(track).unwrap().devices()[0].id();
    let (applied, _) = h.applied(applied);
    let event = h.run(Request::AddNativeDevice {
        track,
        class: hex_engine::NativeDeviceClass::Effect,
        type_id: Box::new(hex_engine::DeviceTypeId::from_static("hex.limiter")),
        before: None,
    });
    let limiter = event.state.project.track(track).unwrap().devices()[1].id();
    let (applied, _) = h.applied(applied);
    let input = Arc::new(
        h.audio
            .as_ref()
            .unwrap()
            .control
            .new_computer_keyboard_input_on_control()
            .unwrap(),
    );
    let keyboard = h.run(Request::PrepareComputerKeyboard {
        project_generation: 0,
        revision: event.state.revision,
        request_id: 1,
        track,
        input: Arc::clone(&input),
    });
    assert!(keyboard.error.is_none(), "{:?}", keyboard.error);
    h.applied(applied);
    h.enable_confirmed_device_inserts();
    let command = |h: &mut ResidentHarness, command| {
        h.audio.as_mut().unwrap().control.command(command).unwrap()
    };
    command(&mut h, PlaybackCommand::Play);
    for _ in 0..40 {
        render_completed_block(&h);
    }
    let before = render_completed_block(&h)[255];
    assert!(before[0].abs() > 0.01);
    command(&mut h, PlaybackCommand::Pause);
    render_completed_block(&h);
    let status = h.audio.as_ref().unwrap().status().unwrap();
    let cursor = status.position.load(Acquire);
    assert!(cursor > 0 && !status.playing.load(Acquire));
    let active = status.recording_source().unwrap();
    let records = h.plugin_records.load(Acquire);
    h.service
        .submit(Request::LoadTrackCatalogDevice {
            project_generation: 0,
            revision: event.state.revision,
            track,
            class: hex_engine::NativeDeviceClass::Effect,
            type_id: hex_engine::DeviceTypeId::from_static("hex.eq"),
            placement: TrackCatalogPlacement::Insert {
                before: Some(limiter),
            },
            control: Arc::new(PluginEffectControl::default()),
        })
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    let result = loop {
        h.pump();
        if let Ok(result) = h.service.try_event() {
            assert!(result.error.is_none(), "EQ on pause: {:?}", result.error);
            assert!(result.device_insert_confirmation.is_none());
            if result.request_complete {
                break result;
            }
        }
        assert!(Instant::now() < deadline, "no EQ receipt");
        render_replay_block(&h);
    };
    let chain = result.state.project.track(track).unwrap().devices();
    assert_eq!(chain.len(), 3);
    assert_eq!((chain[0].id(), chain[2].id()), (hosted, limiter));
    let status = h.audio.as_ref().unwrap().status().unwrap();
    assert_eq!(status.position.load(Acquire), cursor);
    assert!(!status.playing.load(Acquire));
    let applied = status.recording_source().unwrap();
    assert_eq!(applied.output_identity, active.output_identity);
    assert_eq!(
        applied.context.editor_revision,
        active.context.editor_revision + 1
    );
    assert_eq!(h.plugin_records.load(Acquire), records);
    command(&mut h, PlaybackCommand::Play);
    // Pause releases the original held note. Play a new one through the
    // retained keyboard route and both workers after the EQ edit.
    render_completed_block(&h);
    // The controlled instrument accepts only middle C on channel zero.
    input.set_key(0, Some((60, 100, 1))).unwrap();
    for _ in 0..12 {
        render_completed_block(&h);
    }
    let after = render_completed_block(&h)[255];
    assert!(
        after[0].abs() > 0.01,
        "silent keyboard after resume: {after:?}"
    );
    input.set_key(0, None).unwrap();
    let status = h.audio.as_ref().unwrap().status().unwrap();
    assert!(status.position.load(Acquire) > cursor && status.playing.load(Acquire));
    assert!(status.render_fault_snapshot().is_none());
    assert_eq!(h.plugin_records.load(Acquire), records);
}
